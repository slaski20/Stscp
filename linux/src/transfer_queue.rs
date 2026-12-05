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
use std::time::{Duration, Instant};

use gtk::glib;

use crate::activity::TransferRecord;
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
    /// A copy from the connected server to another one: the target's name.
    pub relay_to: Option<String>,
    state: RefCell<TransferState>,
    /// Shown after “Done”, e.g. “SHA-256 ✓” or “old version kept”.
    notes: RefCell<Vec<String>>,
}

impl TransferTask {
    pub fn new(id: u64, direction: Direction, name: &str, is_move: bool) -> Self {
        Self {
            id,
            direction,
            name: name.into(),
            is_move,
            relay_to: None,
            state: RefCell::new(TransferState::Queued),
            notes: RefCell::new(Vec::new()),
        }
    }

    pub fn notes(&self) -> Vec<String> {
        self.notes.borrow().clone()
    }

    fn add_note(&self, note: impl Into<String>) {
        self.notes.borrow_mut().push(note.into());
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

/// How many finished transfers the Activity Summary remembers.
pub const HISTORY_LIMIT: usize = 200;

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
    /// Finished transfers for the Activity Summary; kept after the list is cleared, in memory only.
    history: RefCell<VecDeque<TransferRecord>>,
    /// Save the old content of a server file before an upload replaces it (Settings).
    keep_versions: Cell<bool>,
    /// Compare SHA-256 sums of both copies after each file transfer (Settings).
    verify: Cell<bool>,
    /// Told about every saved version (session, path, version), so the window can log it for Undo.
    on_overwrite: RefCell<Option<OverwriteFn>>,
}

pub type OverwriteFn = Rc<dyn Fn(&Arc<SshSession>, &str, String)>;

/// What the SHA-256 comparison of a finished file transfer found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checksum {
    Match,
    /// The server has no `sha256sum`, `shasum` or `sha256`.
    Unavailable,
    Mismatch,
}

/// Compares a local file with a server file by SHA-256. Blocking.
pub fn compare_checksums(session: &SshSession, local: &std::path::Path, remote: &str) -> Result<Checksum, String> {
    let Some(remote) = session.sha256(remote).map_err(|e| e.to_string())? else { return Ok(Checksum::Unavailable) };
    let local = crate::sha256::file(local).map_err(|e| format!("Cannot read {}: {e}", local.display()))?;
    Ok(if local == remote { Checksum::Match } else { Checksum::Mismatch })
}

const MISMATCH: &str = "The SHA-256 sums differ: the copy is not identical to the original (the connection may have \
                        corrupted it, or the file changed during the transfer). Transfer it again.";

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
            history: RefCell::new(VecDeque::new()),
            keep_versions: Cell::new(true),
            verify: Cell::new(true),
            on_overwrite: RefCell::new(None),
        })
    }

    pub fn set_safety(&self, keep_versions: bool, verify: bool) {
        self.keep_versions.set(keep_versions);
        self.verify.set(verify);
    }

    pub fn set_overwrite_handler(&self, handler: impl Fn(&Arc<SshSession>, &str, String) + 'static) {
        *self.on_overwrite.borrow_mut() = Some(Rc::new(handler));
    }

    /// Runs the SHA-256 comparison when enabled; a mismatch fails the task. Returns whether the
    /// copy may be trusted (also when the server cannot compute sums).
    async fn verify_copy(&self, task: &TransferTask, session: &Arc<SshSession>, local: &std::path::Path, remote: &str) -> bool {
        if !self.verify.get() {
            return true;
        }
        let (session, local, remote) = (session.clone(), local.to_path_buf(), remote.to_string());
        match blocking(move || compare_checksums(&session, &local, &remote)).await {
            Ok(Checksum::Match) => {
                task.add_note("SHA-256 ✓");
                true
            }
            Ok(Checksum::Unavailable) => {
                task.add_note("not verified: no sha256sum on the server");
                true
            }
            Ok(Checksum::Mismatch) => {
                task.set_state(TransferState::Failed(MISMATCH.into()));
                false
            }
            Err(error) => {
                task.set_state(TransferState::Failed(format!("Copied, but the copy could not be verified: {error}")));
                false
            }
        }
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
        let record = TransferRecord {
            direction: Direction::Upload,
            local: local_path.to_string_lossy().into_owned(),
            remote: remote_path.clone(),
            is_directory,
            bytes: total,
            seconds: 0.0,
            compressed: compress,
            is_move: move_source,
            error: None,
        };
        self.enqueue(Box::pin(async move {
            task.set_state(TransferState::Running(total.map(|_| 0.0)));
            let started = Instant::now();
            queue.notify();
            // The file about to be replaced is kept as a version, so the overwrite can be undone.
            if !is_directory && queue.keep_versions.get() {
                let (worker, remote) = (session.clone(), remote_path.clone());
                match blocking(move || worker.save_version(&remote)).await {
                    Ok(Some(version)) => {
                        task.add_note("old version kept");
                        let handler = queue.on_overwrite.borrow().clone();
                        if let Some(handler) = handler {
                            handler(&session, &remote_path, version);
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        task.set_state(TransferState::Failed(format!(
                            "{error} Nothing was uploaded. (Settings > Keep versions of replaced server files)"
                        )));
                        queue.remember(record, &task, started);
                        queue.notify();
                        return;
                    }
                }
            }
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
                queue.remember(record, &task, started);
                queue.notify();
                return;
            }
            if !is_directory && !queue.verify_copy(&task, &session, &local_path, &remote_path).await {
                queue.remember(record, &task, started);
                queue.notify();
                completion();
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
            queue.remember(record, &task, started);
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
        let record = TransferRecord {
            direction: Direction::Download,
            local: local_path.to_string_lossy().into_owned(),
            remote: remote_path.clone(),
            is_directory,
            bytes: total,
            seconds: 0.0,
            compressed: compress,
            is_move: move_source,
            error: None,
        };
        self.enqueue(Box::pin(async move {
            let started = Instant::now();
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
                queue.remember(record, &task, started);
                queue.notify();
                return;
            }
            if !is_directory && !queue.verify_copy(&task, &session, &local_path, &remote_path).await {
                queue.remember(record, &task, started);
                queue.notify();
                completion();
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
            queue.remember(record, &task, started);
            completion();
        }));
    }

    /// Copies `source_path` from the `source` server into `target_folder` on the `target` server
    /// (see `SshSession::relay_to`); files are verified by SHA-256 on both servers when enabled.
    /// `completion` gets the error, if any.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_relay(
        self: &Rc<Self>,
        source: Arc<SshSession>,
        target: Arc<SshSession>,
        target_name: &str,
        source_path: String,
        target_folder: String,
        is_directory: bool,
        compress: bool,
        completion: impl Fn(Option<String>) + 'static,
    ) {
        let id = self.next_id.get() + 1;
        self.next_id.set(id);
        let mut task = TransferTask::new(id, Direction::Upload, &crate::remote_path::name(&source_path), false);
        task.relay_to = Some(target_name.to_string());
        let task = Rc::new(task);
        self.tasks.borrow_mut().push(task.clone());
        self.notify();
        let queue = self.clone();
        self.enqueue(Box::pin(async move {
            task.set_state(TransferState::Running(None));
            queue.notify();
            let result = {
                let (source, target, path, folder) = (source.clone(), target.clone(), source_path.clone(), target_folder.clone());
                blocking(move || source.relay_to(&target, &path, &folder, compress)).await
            };
            if let Err(error) = result {
                task.set_state(TransferState::Failed(error.to_string()));
                queue.notify();
                completion(Some(error.to_string()));
                return;
            }
            if !is_directory && queue.verify.get() {
                let copy = crate::remote_path::join(&target_folder, &crate::remote_path::name(&source_path));
                let (source, target, path) = (source.clone(), target.clone(), source_path.clone());
                let sums = blocking(move || Ok::<_, crate::ssh::SshError>((source.sha256(&path)?, target.sha256(&copy)?))).await;
                match sums {
                    Ok((Some(a), Some(b))) if a == b => task.add_note("SHA-256 ✓"),
                    Ok((Some(_), Some(_))) => task.set_state(TransferState::Failed(MISMATCH.into())),
                    Ok(_) => task.add_note("not verified: no sha256sum on a server"),
                    Err(error) => {
                        task.set_state(TransferState::Failed(format!("Copied, but the copy could not be verified: {error}")))
                    }
                }
            }
            queue.finish(&task);
            completion(match task.state() {
                TransferState::Failed(message) => Some(message),
                _ => None,
            });
        }));
    }

    /// Finished transfers, oldest first (at most `HISTORY_LIMIT`).
    pub fn history(&self) -> Vec<TransferRecord> {
        self.history.borrow().iter().cloned().collect()
    }

    /// Adds a finished transfer to the history with its time and outcome.
    fn remember(&self, mut record: TransferRecord, task: &TransferTask, started: Instant) {
        record.seconds = started.elapsed().as_secs_f64();
        record.error = match task.state() {
            TransferState::Failed(message) => Some(message),
            _ => None,
        };
        let mut history = self.history.borrow_mut();
        history.push_back(record);
        while history.len() > HISTORY_LIMIT {
            history.pop_front();
        }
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
            queue.set_safety(false, false);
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
            queue.set_safety(false, false);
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
    fn upload_keeps_the_replaced_version_and_a_checksum_mismatch_fails() {
        let dir = std::env::temp_dir().join(format!("stscp-sum-{}", crate::site::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("app.conf");
        std::fs::write(&local, "new").unwrap();
        // The server keeps a version, then reports a different sum than the local file has.
        let stub = Stub::new(|_, args| {
            let script = args.iter().find(|a| a.contains("vdir()")).cloned().unwrap_or_default();
            if script.contains("save \"$1\" \"$2\"") {
                return ProcessResult::new(0, "/home/u/.stscp-trash/versions/srv/app.conf/v1\n", "");
            }
            if args.iter().any(|a| a.contains("sha256sum")) {
                return ProcessResult::new(0, &format!("{}\n", "0".repeat(64)), "");
            }
            ProcessResult::new(0, "", "")
        });
        let session = stub.session();
        session.connect(&profile(), None).unwrap();
        let logged = Rc::new(RefCell::new(Vec::new()));
        run_local(async {
            let queue = TransferQueue::new(3, no_trash());
            let log = logged.clone();
            queue.set_overwrite_handler(move |_, path, version| log.borrow_mut().push((path.to_string(), version)));
            let done = Rc::new(Cell::new(false));
            let d = done.clone();
            queue.enqueue_upload(session.clone(), local.clone(), "/srv/app.conf".into(), false, false, false, Vec::new(),
                                 move || d.set(true));
            wait_until(|| done.get()).await;
            let task = &queue.tasks()[0];
            assert!(matches!(task.state(), TransferState::Failed(ref m) if m.contains("SHA-256")), "{:?}", task.state());
            assert_eq!(task.notes(), ["old version kept"]);
        });
        assert_eq!(*logged.borrow(), [("/srv/app.conf".to_string(), "/home/u/.stscp-trash/versions/srv/app.conf/v1".to_string())]);
        // The version was saved before the upload started.
        let calls = stub.calls();
        let save = calls.iter().position(|c| c.arguments.iter().any(|a| a.contains("vdir()"))).unwrap();
        let upload = calls.iter().position(|c| c.executable == scp_path()).unwrap();
        assert!(save < upload);
        std::fs::remove_dir_all(dir).unwrap();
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
            queue.set_safety(false, false);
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
