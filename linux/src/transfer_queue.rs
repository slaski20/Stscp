// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Runs up to `max_concurrent` uploads/downloads at once (port of `TransferQueue.swift`),
//! polling file size on the side to approximate progress, since `scp`/`ssh` expose no
//! machine-readable progress when piped.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::glib;

use crate::background::blocking;
use crate::ssh::{Direction, SshSession};

#[derive(Clone, Debug, PartialEq)]
pub enum TransferState {
    Queued,
    Running(Option<f64>),
    Completed,
    Failed(String),
}

pub struct TransferTask {
    pub id: u64,
    pub direction: Direction,
    pub name: String,
    /// A move removes the source after the copy has been verified.
    pub is_move: bool,
    state: RefCell<TransferState>,
}

impl TransferTask {
    pub fn new(id: u64, direction: Direction, name: &str, is_move: bool) -> Self {
        Self { id, direction, name: name.into(), is_move, state: RefCell::new(TransferState::Queued) }
    }

    pub fn state(&self) -> TransferState {
        self.state.borrow().clone()
    }

    pub fn set_state(&self, state: TransferState) {
        *self.state.borrow_mut() = state;
    }

    /// Progress never reopens a finished or failed transfer.
    pub fn update_progress(&self, progress: f64) {
        let mut state = self.state.borrow_mut();
        if matches!(*state, TransferState::Running(_)) {
            *state = TransferState::Running(Some(progress.clamp(0.0, 1.0)));
        }
    }

    fn is_failed(&self) -> bool {
        matches!(*self.state.borrow(), TransferState::Failed(_))
    }
}

pub type TrashFn = Rc<dyn Fn(&std::path::Path) -> Result<(), String>>;
type Job = Pin<Box<dyn Future<Output = ()>>>;

pub struct TransferQueue {
    tasks: RefCell<Vec<Rc<TransferTask>>>,
    max_concurrent: Cell<usize>,
    pending: RefCell<VecDeque<Job>>,
    running: Cell<usize>,
    next_id: Cell<u64>,
    listeners: RefCell<Vec<Rc<dyn Fn()>>>,
    trash: TrashFn,
}

pub fn local_file_size(path: &std::path::Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// Moves a local item to the desktop Trash.
pub fn trash_with_gio(path: &std::path::Path) -> Result<(), String> {
    use gtk::gio::prelude::*;
    gtk::gio::File::for_path(path).trash(gtk::gio::Cancellable::NONE).map_err(|e| describe_trash_error(&e))
}

/// Some locations (network shares, removable media without a `.Trash` folder) have no Trash;
/// say so instead of a bare "not supported".
pub fn describe_trash_error(error: &glib::Error) -> String {
    if error.matches(gtk::gio::IOErrorEnum::NotSupported) {
        format!("This location has no Trash ({error}). Delete the item with the file manager instead.")
    } else if error.matches(gtk::gio::IOErrorEnum::PermissionDenied) {
        format!("Permission denied: {error}")
    } else {
        error.to_string()
    }
}

impl TransferQueue {
    pub fn new(max_concurrent: usize, trash: TrashFn) -> Rc<Self> {
        Rc::new(Self {
            tasks: RefCell::new(Vec::new()),
            max_concurrent: Cell::new(max_concurrent),
            pending: RefCell::new(VecDeque::new()),
            running: Cell::new(0),
            next_id: Cell::new(0),
            listeners: RefCell::new(Vec::new()),
            trash,
        })
    }

    pub fn tasks(&self) -> Vec<Rc<TransferTask>> {
        self.tasks.borrow().clone()
    }

    pub fn connect_changed(&self, listener: impl Fn() + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }

    fn notify(&self) {
        let listeners: Vec<Rc<dyn Fn()>> = self.listeners.borrow().clone();
        for listener in listeners {
            listener();
        }
    }

    pub fn set_max_concurrent(self: &Rc<Self>, value: usize) {
        self.max_concurrent.set(value);
        self.process_next();
    }

    fn add_task(&self, direction: Direction, name: &str, is_move: bool) -> Rc<TransferTask> {
        let id = self.next_id.get() + 1;
        self.next_id.set(id);
        let task = Rc::new(TransferTask::new(id, direction, name, is_move));
        self.tasks.borrow_mut().push(task.clone());
        self.notify();
        task
    }

    /// Repeats `probe` until `done` is set, feeding its byte count into the task's progress.
    fn poll_progress(
        self: &Rc<Self>,
        task: &Rc<TransferTask>,
        total: u64,
        interval: Duration,
        done: Rc<Cell<bool>>,
        probe: impl Fn() -> Pin<Box<dyn Future<Output = u64>>> + 'static,
    ) {
        let queue = Rc::downgrade(self);
        let task = Rc::downgrade(task);
        glib::spawn_future_local(async move {
            while !done.get() {
                glib::timeout_future(interval).await;
                if done.get() {
                    return;
                }
                let current = probe().await;
                let (Some(queue), Some(task)) = (queue.upgrade(), task.upgrade()) else { return };
                if done.get() || total == 0 {
                    continue;
                }
                task.update_progress(current as f64 / total as f64);
                queue.notify();
            }
        });
    }

    /// With `move_source`, the local item goes to the Trash once the remote copy has the same size.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_upload(
        self: &Rc<Self>,
        session: Arc<SshSession>,
        local_path: PathBuf,
        remote_path: String,
        is_directory: bool,
        move_source: bool,
        compress: bool,
        exclude: Vec<String>,
        completion: impl Fn() + 'static,
    ) -> Rc<TransferTask> {
        let total = if is_directory { None } else { local_file_size(&local_path) };
        let name = local_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let task = self.add_task(Direction::Upload, &name, move_source);
        let handle = task.clone();
        let queue = self.clone();
        self.enqueue(Box::pin(async move {
            task.set_state(TransferState::Running(total.map(|_| 0.0)));
            queue.notify();
            let done = Rc::new(Cell::new(false));
            if let Some(total) = total {
                let (session, remote) = (session.clone(), remote_path.clone());
                queue.poll_progress(&task, total, Duration::from_millis(700), done.clone(), move || {
                    let (session, remote) = (session.clone(), remote.clone());
                    Box::pin(async move { blocking(move || session.file_size(&remote)).await.unwrap_or(0) })
                });
            }
            let result = {
                let (session, local, remote) =
                    (session.clone(), local_path.to_string_lossy().into_owned(), remote_path.clone());
                blocking(move || session.upload_excluding(&local, &remote, is_directory, compress, &exclude)).await
            };
            done.set(true);
            if let Err(error) = result {
                task.set_state(TransferState::Failed(error.to_string()));
                queue.notify();
                return;
            }
            if move_source {
                let verified = match total {
                    Some(total) => {
                        let (session, remote) = (session.clone(), remote_path.clone());
                        blocking(move || session.file_size(&remote)).await == Some(total)
                    }
                    None => true,
                };
                let trash = queue.trash.clone();
                let local = local_path.clone();
                remove_source(&task, verified, async move { trash(&local) }).await;
            }
            queue.finish(&task);
            completion();
        }));
        handle
    }

    /// With `move_source`, the remote item is deleted once the local copy has the same size.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_download(
        self: &Rc<Self>,
        session: Arc<SshSession>,
        remote_path: String,
        local_path: PathBuf,
        remote_size: Option<u64>,
        is_directory: bool,
        move_source: bool,
        compress: bool,
        exclude: Vec<String>,
        completion: impl Fn() + 'static,
    ) {
        let total = if is_directory { None } else { remote_size };
        let name = local_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let task = self.add_task(Direction::Download, &name, move_source);
        let queue = self.clone();
        self.enqueue(Box::pin(async move {
            task.set_state(TransferState::Running(total.map(|_| 0.0)));
            queue.notify();
            let done = Rc::new(Cell::new(false));
            if let Some(total) = total {
                let local = local_path.clone();
                queue.poll_progress(&task, total, Duration::from_millis(500), done.clone(), move || {
                    let size = local_file_size(&local).unwrap_or(0);
                    Box::pin(async move { size })
                });
            }
            let result = {
                let (session, local, remote) =
                    (session.clone(), local_path.to_string_lossy().into_owned(), remote_path.clone());
                blocking(move || session.download_excluding(&remote, &local, is_directory, compress, &exclude)).await
            };
            done.set(true);
            if let Err(error) = result {
                task.set_state(TransferState::Failed(error.to_string()));
                queue.notify();
                return;
            }
            if move_source {
                let verified = if is_directory {
                    local_path.is_dir()
                } else {
                    let expected = match total {
                        Some(total) => Some(total),
                        None => {
                            let (session, remote) = (session.clone(), remote_path.clone());
                            blocking(move || session.file_size(&remote)).await
                        }
                    };
                    expected.is_some() && local_file_size(&local_path) == expected
                };
                let (session, remote) = (session.clone(), remote_path.clone());
                remove_source(&task, verified, async move {
                    blocking(move || session.remove(&remote, is_directory)).await.map_err(|e| e.to_string())
                })
                .await;
            }
            queue.finish(&task);
            completion();
        }));
    }

    fn finish(&self, task: &TransferTask) {
        if !task.is_failed() {
            task.set_state(TransferState::Completed);
        }
        self.notify();
    }

    /// Removes done and failed transfers; queued and running ones stay. An empty queue hides the panel.
    pub fn clear_finished(&self) {
        self.tasks
            .borrow_mut()
            .retain(|t| matches!(t.state(), TransferState::Queued | TransferState::Running(_)));
        self.notify();
    }

    fn enqueue(self: &Rc<Self>, job: Job) {
        self.pending.borrow_mut().push_back(job);
        self.process_next();
    }

    fn process_next(self: &Rc<Self>) {
        while self.running.get() < self.max_concurrent.get().max(1) {
            let Some(job) = self.pending.borrow_mut().pop_front() else { return };
            self.running.set(self.running.get() + 1);
            let queue = self.clone();
            glib::spawn_future_local(async move {
                job.await;
                queue.running.set(queue.running.get() - 1);
                queue.process_next();
            });
        }
    }

    #[cfg(test)]
    pub fn push_task_for_test(&self, state: TransferState) {
        let task = self.add_task(Direction::Upload, "file", false);
        task.set_state(state);
    }

    #[cfg(test)]
    pub fn running_count(&self) -> usize {
        self.running.get()
    }
}

/// Never removes a source whose copy could not be confirmed.
async fn remove_source(task: &TransferTask, verified: bool, remove: impl Future<Output = Result<(), String>>) {
    if !verified {
        task.set_state(TransferState::Failed("Copied, but the copy could not be verified. The source was kept.".into()));
        return;
    }
    if let Err(error) = remove.await {
        task.set_state(TransferState::Failed(format!("Copied, but the source could not be removed: {error}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::run_local;
    use crate::process::ProcessResult;
    use crate::ssh::tests::{profile, Stub};
    use crate::ssh::{scp_path, ssh_path};
    use std::sync::Mutex;

    fn no_trash() -> TrashFn {
        Rc::new(|_| Err("trash not available in tests".into()))
    }

    async fn wait_until(condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            glib::timeout_future(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    #[test]
    fn progress_cannot_reopen_terminal_transfers() {
        let task = TransferTask::new(1, Direction::Upload, "file", false);
        task.set_state(TransferState::Running(Some(0.0)));
        task.update_progress(0.5);
        assert_eq!(task.state(), TransferState::Running(Some(0.5)));
        task.set_state(TransferState::Completed);
        task.update_progress(0.9);
        assert_eq!(task.state(), TransferState::Completed);
        task.set_state(TransferState::Failed("failed".into()));
        task.update_progress(1.0);
        assert_eq!(task.state(), TransferState::Failed("failed".into()));
    }

    #[test]
    fn clear_finished_removes_failed_but_keeps_active_transfers() {
        let queue = TransferQueue::new(3, no_trash());
        for state in [
            TransferState::Completed,
            TransferState::Failed("Failure".into()),
            TransferState::Queued,
            TransferState::Running(Some(0.3)),
        ] {
            queue.push_task_for_test(state);
        }
        queue.clear_finished();
        let states: Vec<TransferState> = queue.tasks().iter().map(|t| t.state()).collect();
        assert_eq!(states, [TransferState::Queued, TransferState::Running(Some(0.3))]);
        queue.tasks().iter().for_each(|t| t.set_state(TransferState::Failed("x".into())));
        queue.clear_finished();
        assert!(queue.tasks().is_empty());
    }

    #[test]
    fn queue_runs_up_to_limit_at_once() {
        // Each scp blocks until released, so the number in flight can be observed.
        let gate = Arc::new(Mutex::new(false));
        let in_flight = Arc::new(Mutex::new((0usize, 0usize))); // (current, peak)
        let (g, f) = (gate.clone(), in_flight.clone());
        let stub = Stub::new(move |exe, _| {
            if exe == scp_path() {
                {
                    let mut counts = f.lock().unwrap();
                    counts.0 += 1;
                    counts.1 = counts.1.max(counts.0);
                }
                while !*g.lock().unwrap() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                f.lock().unwrap().0 -= 1;
            }
            ProcessResult::new(0, "", "")
        });
        let session = stub.session();
        session.connect(&profile(), None).unwrap();
        run_local(async {
            let queue = TransferQueue::new(2, no_trash());
            let finished = Rc::new(Cell::new(0));
            for i in 0..5 {
                let finished = finished.clone();
                queue.enqueue_download(session.clone(), format!("/srv/{i}"), PathBuf::from(format!("/nonexistent/{i}")),
                                       None, false, false, false, Vec::new(), move || finished.set(finished.get() + 1));
            }
            wait_until(|| in_flight.lock().unwrap().0 == 2).await;
            assert_eq!(queue.running_count(), 2);
            *gate.lock().unwrap() = true;
            wait_until(|| finished.get() == 5).await;
            assert_eq!(in_flight.lock().unwrap().1, 2);
            assert!(queue.tasks().iter().all(|t| t.state() == TransferState::Completed));
        });
    }

    #[test]
    fn move_keeps_source_when_copy_cannot_be_verified() {
        // The download "succeeds" but writes nothing, so sizes differ and the remote file must stay.
        let stub = Stub::new(|_, args| {
            if args.iter().any(|a| a.contains("stat")) {
                return ProcessResult::new(0, "42\n", "");
            }
            ProcessResult::new(0, "", "")
        });
        let session = stub.session();
        session.connect(&profile(), None).unwrap();
        run_local(async {
            let queue = TransferQueue::new(3, no_trash());
            let done = Rc::new(Cell::new(false));
            let d = done.clone();
            queue.enqueue_download(session.clone(), "/srv/a.bin".into(), PathBuf::from("/nonexistent/a.bin"),
                                   Some(42), false, true, false, Vec::new(), move || d.set(true));
            wait_until(|| done.get()).await;
            let state = queue.tasks()[0].state();
            assert!(matches!(state, TransferState::Failed(ref m) if m.contains("could not be verified")), "{state:?}");
        });
        assert!(!stub.calls().iter().any(|c| c.arguments.contains(&"'/bin/rm'".to_string())));
    }

    #[test]
    fn verified_move_deletes_remote_source() {
        let dir = std::env::temp_dir().join(format!("stscp-move-{}", crate::site::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.bin");
        let target = local.clone();
        let stub = Stub::new(move |exe, _| {
            if exe == scp_path() {
                std::fs::write(&target, vec![0u8; 42]).unwrap();
            }
            ProcessResult::new(0, "", "")
        });
        let session = stub.session();
        session.connect(&profile(), None).unwrap();
        run_local(async {
            let queue = TransferQueue::new(3, no_trash());
            let done = Rc::new(Cell::new(false));
            let d = done.clone();
            queue.enqueue_download(session.clone(), "/srv/a.bin".into(), local.clone(), Some(42), false, true, false, Vec::new(),
                                   move || d.set(true));
            wait_until(|| done.get()).await;
            assert_eq!(queue.tasks()[0].state(), TransferState::Completed);
        });
        let removal = stub
            .calls()
            .into_iter()
            .find(|c| c.executable == ssh_path() && c.arguments.contains(&"'/bin/rm'".to_string()))
            .expect("remote source removed");
        assert!(removal.arguments.ends_with(&["'/bin/rm'".into(), "'-f'".into(), "'--'".into(), "'/srv/a.bin'".into()]));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
