// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! State of the remote panel (port of `RemotePanelModel` in `RemoteModels.swift`).
//! Lives on the UI thread; SSH calls run on worker threads via `blocking`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use crate::background::{blocking, RequestIds};
use crate::batch_rename::{self, PreviewRow};
use crate::journal::{self, Journal, ModeChange, Operation};
use crate::permissions;
use crate::remote_path;
use crate::site::{session_passwords, AuthMethod, SiteProfile};
use crate::ssh::{FindQuery, ItemKind, SshSession, TrashOutcome};
use crate::sorting::{ls_date_key, sort_items, Day, SortOrder, Sortable};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RemoteFileItem {
    pub path: String,
    pub name: String,
    pub is_directory: bool,
    pub is_symlink: bool,
    pub size: Option<u64>,
    pub modified_raw: String,
    pub permissions: String,
    pub is_parent: bool,
}

impl RemoteFileItem {
    pub fn id(&self) -> String {
        if self.is_parent {
            format!("parent::{}", self.path)
        } else {
            self.path.clone()
        }
    }
}

impl Sortable for RemoteFileItem {
    fn sort_name(&self) -> &str {
        &self.name
    }
    fn sort_is_directory(&self) -> bool {
        self.is_directory
    }
    fn sort_size(&self) -> Option<u64> {
        self.size
    }
    fn sort_modified(&self, today: Day) -> Option<i64> {
        ls_date_key(&self.modified_raw, today)
    }
    fn sort_kind(&self) -> &str {
        &self.permissions
    }
}

/// Matches of a smart search, shown in the panel instead of the folder until the user goes back.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchResults {
    /// What was searched for, in the user's words.
    pub title: String,
    /// The folder that was searched; names are shown relative to it.
    pub root: String,
    pub items: Vec<RemoteFileItem>,
    /// More matches exist than are shown.
    pub truncated: bool,
    /// Run again by Refresh.
    pub query: FindQuery,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Failed(String),
}

pub type SessionFactory = Box<dyn Fn() -> Arc<SshSession>>;

pub struct RemotePanelModel {
    pub state: RefCell<ConnectionState>,
    pub profile: RefCell<Option<SiteProfile>>,
    pub current_path: RefCell<String>,
    pub items: RefCell<Vec<RemoteFileItem>>,
    pub selection: RefCell<HashSet<String>>,
    pub query: RefCell<String>,
    pub show_hidden: Cell<bool>,
    pub sort: Cell<SortOrder>,
    pub error: RefCell<Option<String>>,
    pub busy: Cell<bool>,
    pub search: RefCell<Option<SearchResults>>,
    /// The remote home folder of the current connection (holds the server trash).
    pub home: RefCell<Option<String>>,
    /// Changes made on this site, newest last; Undo reverses the newest.
    pub journal: RefCell<Journal>,
    undoing: Cell<bool>,
    session: RefCell<Arc<SshSession>>,
    make_session: SessionFactory,
    ids: RequestIds,
    connection_id: Cell<u64>,
    reload_id: Cell<u64>,
    listeners: RefCell<Vec<Rc<dyn Fn()>>>,
}

impl RemotePanelModel {
    pub fn new(make_session: SessionFactory) -> Rc<Self> {
        let session = make_session();
        Rc::new(Self {
            state: RefCell::new(ConnectionState::Disconnected),
            profile: RefCell::new(None),
            current_path: RefCell::new(".".into()),
            items: RefCell::new(Vec::new()),
            selection: RefCell::new(HashSet::new()),
            query: RefCell::new(String::new()),
            show_hidden: Cell::new(false),
            sort: Cell::new(SortOrder::default()),
            error: RefCell::new(None),
            busy: Cell::new(false),
            search: RefCell::new(None),
            home: RefCell::new(None),
            journal: RefCell::new(Journal::default()),
            undoing: Cell::new(false),
            session: RefCell::new(session),
            make_session,
            ids: RequestIds::default(),
            connection_id: Cell::new(0),
            reload_id: Cell::new(0),
            listeners: RefCell::new(Vec::new()),
        })
    }

    pub fn connect_changed(&self, listener: impl Fn() + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }

    pub fn notify(&self) {
        let listeners: Vec<Rc<dyn Fn()>> = self.listeners.borrow().clone();
        for listener in listeners {
            listener();
        }
    }

    pub fn set_error(&self, message: impl Into<String>) {
        *self.error.borrow_mut() = Some(message.into());
        self.notify();
    }

    pub fn session(&self) -> Arc<SshSession> {
        self.session.borrow().clone()
    }

    pub fn is_connected(&self) -> bool {
        *self.state.borrow() == ConnectionState::Connected
    }

    pub fn current_path(&self) -> String {
        self.current_path.borrow().clone()
    }

    /// Changes on every connect/disconnect; drag payloads carry it so a drop from another
    /// window (or an older connection) cannot download paths from the wrong server.
    pub fn connection_token(&self) -> u64 {
        self.connection_id.get()
    }

    fn parent_item(&self) -> Option<RemoteFileItem> {
        let path = self.current_path();
        if !self.is_connected() || path == "/" {
            return None;
        }
        Some(RemoteFileItem {
            path: remote_path::parent(&path),
            name: "..".into(),
            is_directory: true,
            is_symlink: false,
            size: None,
            modified_raw: String::new(),
            permissions: String::new(),
            is_parent: true,
        })
    }

    /// While search results are shown, ".." leads back to the folder instead of its parent.
    fn back_item(&self) -> Option<RemoteFileItem> {
        if self.search.borrow().is_none() {
            return self.parent_item();
        }
        let mut item = self.parent_item().unwrap_or(RemoteFileItem {
            path: String::new(),
            name: String::new(),
            is_directory: true,
            is_symlink: false,
            size: None,
            modified_raw: String::new(),
            permissions: String::new(),
            is_parent: true,
        });
        item.path = self.current_path();
        Some(item)
    }

    pub fn visible_items(&self) -> Vec<RemoteFileItem> {
        let query = self.query.borrow().trim().to_lowercase();
        let mut result: Vec<RemoteFileItem> = self.back_item().into_iter().collect();
        let search = self.search.borrow();
        let items = self.items.borrow();
        let source = search.as_ref().map(|s| &s.items).unwrap_or(&items);
        result.extend(source.iter().filter(|i| query.is_empty() || i.name.to_lowercase().contains(&query)).cloned());
        result
    }

    pub fn is_showing_search(&self) -> bool {
        self.search.borrow().is_some()
    }

    /// Back to the folder listing (".." or Escape while search results are shown).
    pub fn clear_search(&self) {
        if self.search.borrow_mut().take().is_some() {
            self.selection.borrow_mut().clear();
            self.query.borrow_mut().clear();
            self.notify();
        }
    }

    /// Reorders the listing by a column without re-reading the folder.
    pub fn set_sort(&self, order: SortOrder) {
        if self.sort.replace(order) == order {
            return;
        }
        sort_items(&mut self.items.borrow_mut(), order);
        if let Some(search) = self.search.borrow_mut().as_mut() {
            sort_items(&mut search.items, order);
        }
        self.notify();
    }

    /// Refresh (Ctrl+R): runs a shown search again, otherwise re-reads the folder.
    pub async fn refresh(self: &Rc<Self>) {
        let search = self.search.borrow().as_ref().map(|s| (s.query.clone(), s.title.clone(), s.limit));
        match search {
            Some((query, title, limit)) => self.run_search(query, title, limit).await,
            None => {
                self.reload().await;
            }
        }
    }

    /// Runs a read-only search on the server and shows the matches in place of the folder.
    pub async fn run_search(self: &Rc<Self>, query: FindQuery, title: String, limit: usize) {
        if !self.is_connected() {
            return;
        }
        let connection = self.connection_id.get();
        let session = self.session();
        self.busy.set(true);
        self.notify();
        let root = query.path.clone();
        let search_query = query.clone();
        let result = blocking(move || session.find(&search_query, limit)).await;
        if self.connection_id.get() != connection {
            return;
        }
        self.busy.set(false);
        match result {
            Ok((entries, truncated)) => {
                let prefix = if root == "/" { "/".to_string() } else { format!("{root}/") };
                let mut items: Vec<RemoteFileItem> = entries
                    .into_iter()
                    .map(|e| RemoteFileItem {
                        name: e.name.strip_prefix(&prefix).unwrap_or(&e.name).to_string(),
                        size: if e.is_directory { None } else { Some(e.size) },
                        path: e.name,
                        is_directory: e.is_directory,
                        is_symlink: e.is_symlink,
                        modified_raw: e.modified_raw,
                        permissions: e.permissions,
                        is_parent: false,
                    })
                    .collect();
                sort_items(&mut items, self.sort.get());
                self.selection.borrow_mut().clear();
                self.query.borrow_mut().clear();
                *self.search.borrow_mut() = Some(SearchResults { title, root, items, truncated, query, limit });
                self.notify();
            }
            Err(error) => self.set_error(error.to_string()),
        }
    }

    pub fn selected_items(&self) -> Vec<RemoteFileItem> {
        let selection = self.selection.borrow();
        self.visible_items().into_iter().filter(|i| !i.is_parent && selection.contains(&i.id())).collect()
    }

    fn reset(&self, state: ConnectionState, profile: Option<SiteProfile>) {
        *self.state.borrow_mut() = state;
        *self.profile.borrow_mut() = profile;
        self.items.borrow_mut().clear();
        self.search.borrow_mut().take();
        self.home.borrow_mut().take();
        self.selection.borrow_mut().clear();
        *self.current_path.borrow_mut() = ".".into();
        self.busy.set(false);
        *self.error.borrow_mut() = None;
    }

    /// On success a password is remembered for this app session only; on failure it is
    /// forgotten so a wrong password is not offered again.
    pub async fn connect(self: &Rc<Self>, profile: SiteProfile, password: Option<String>) {
        let request = self.ids.next();
        self.connection_id.set(request);
        self.reload_id.set(self.ids.next());
        let previous = self.session.replace((self.make_session)());
        let session = self.session();
        self.reset(ConnectionState::Connecting, Some(profile.clone()));
        self.notify();
        blocking(move || previous.disconnect()).await;
        if self.connection_id.get() != request {
            return;
        }

        let result = {
            let (session, profile, password) = (session.clone(), profile.clone(), password.clone());
            blocking(move || {
                session.connect(&profile, password.as_deref())?;
                session.remote_home_directory()
            })
            .await
        };
        let connected = session.is_connected();
        if profile.auth_method == AuthMethod::Password {
            match (&password, connected) {
                (Some(password), true) => session_passwords::set(&profile.id, password),
                (_, false) if self.connection_id.get() == request => session_passwords::remove(&profile.id),
                _ => {}
            }
        }
        if self.connection_id.get() != request {
            let session = session.clone();
            blocking(move || session.disconnect()).await;
            return;
        }
        match result {
            Ok(home) => {
                let requested = profile.remote_path.trim();
                let start = remote_path::resolve(if requested.is_empty() { "." } else { requested }, &home);
                *self.home.borrow_mut() = Some(home);
                // The log survives reconnecting to the same site, not switching to another one.
                self.journal.borrow_mut().bind(&profile.id);
                *self.state.borrow_mut() = ConnectionState::Connected;
                self.notify();
                self.navigate(&start).await;
            }
            Err(error) => {
                {
                    let session = session.clone();
                    blocking(move || session.disconnect()).await;
                }
                if self.connection_id.get() != request {
                    return;
                }
                *self.state.borrow_mut() = ConnectionState::Failed(error.to_string());
                self.notify();
            }
        }
    }

    pub async fn disconnect(self: &Rc<Self>) {
        self.connection_id.set(self.ids.next());
        self.reload_id.set(self.ids.next());
        let previous = self.session.replace((self.make_session)());
        self.reset(ConnectionState::Disconnected, None);
        self.notify();
        blocking(move || previous.disconnect()).await;
    }

    /// Ends the connection right away, without the main loop (window closing, app quitting).
    pub fn disconnect_now(&self) {
        self.connection_id.set(self.ids.next());
        let previous = self.session.replace((self.make_session)());
        previous.disconnect();
    }

    /// Returns `false` only when this listing failed; superseded listings count as success.
    pub async fn reload(self: &Rc<Self>) -> bool {
        if !self.is_connected() {
            return false;
        }
        let request = self.ids.next();
        self.reload_id.set(request);
        let path = self.current_path();
        self.busy.set(true);
        self.notify();
        let session = self.session();
        let listing_path = path.clone();
        let result = blocking(move || session.list_directory(&listing_path)).await;
        if self.reload_id.get() != request {
            return true;
        }
        self.busy.set(false);
        if !self.is_connected() {
            self.notify();
            return true;
        }
        match result {
            Ok(entries) => {
                let show_hidden = self.show_hidden.get();
                let mut items: Vec<RemoteFileItem> = entries
                    .into_iter()
                    .filter(|e| show_hidden || !e.name.starts_with('.'))
                    .map(|e| RemoteFileItem {
                        path: remote_path::join(&path, &e.name),
                        size: if e.is_directory { None } else { Some(e.size) },
                        name: e.name,
                        is_directory: e.is_directory,
                        is_symlink: e.is_symlink,
                        modified_raw: e.modified_raw,
                        permissions: e.permissions,
                        is_parent: false,
                    })
                    .collect();
                sort_items(&mut items, self.sort.get());
                *self.items.borrow_mut() = items;
                let ids: HashSet<String> = self.visible_items().iter().map(RemoteFileItem::id).collect();
                self.selection.borrow_mut().retain(|id| ids.contains(id));
                self.notify();
                true
            }
            Err(error) => {
                self.items.borrow_mut().clear();
                self.selection.borrow_mut().clear();
                self.set_error(error.to_string());
                false
            }
        }
    }

    pub async fn navigate(self: &Rc<Self>, path: &str) {
        if !self.is_connected() {
            return;
        }
        let previous = self.current_path();
        let target = remote_path::resolve(path, &previous);
        *self.current_path.borrow_mut() = target.clone();
        self.search.borrow_mut().take();
        self.selection.borrow_mut().clear();
        self.query.borrow_mut().clear();
        self.notify();
        // A mistyped or unreadable path must not leave the panel stranded on an empty listing.
        let connection = self.connection_id.get();
        if !self.reload().await
            && self.connection_id.get() == connection
            && self.current_path() == target
            && previous.starts_with('/')
            && previous != target
        {
            let error = self.error.borrow().clone();
            *self.current_path.borrow_mut() = previous;
            self.reload().await;
            if error.is_some() && self.error.borrow().is_none() {
                *self.error.borrow_mut() = error;
                self.notify();
            }
        }
    }

    pub async fn go_parent(self: &Rc<Self>) {
        if self.search.borrow().is_some() {
            self.clear_search();
            return;
        }
        let path = self.current_path();
        if self.is_connected() && path != "/" {
            self.navigate(&remote_path::parent(&path)).await;
        }
    }

    pub async fn open(self: &Rc<Self>, item: &RemoteFileItem) {
        if item.is_parent || item.is_directory {
            self.navigate(&item.path).await;
        } else if item.is_symlink && self.is_connected() {
            // `ls -l` reports links as `l`, so ask the server whether the link points at a folder.
            let session = self.session();
            let probe = session.clone();
            let path = item.path.clone();
            let kinds = blocking(move || probe.item_kinds(&[path])).await;
            if matches!(kinds.as_deref(), Ok([ItemKind::Directory])) && Arc::ptr_eq(&session, &self.session()) {
                self.navigate(&item.path).await;
            }
        }
    }

    pub async fn create_folder(self: &Rc<Self>, name: &str) {
        let name = name.trim().to_string();
        if !self.is_connected() || !self.valid_entry_name(&name) {
            return;
        }
        let session = self.session();
        let site = self.journal.borrow().site.clone();
        let path = remote_path::join(&self.current_path(), &name);
        let target = path.clone();
        // Only a folder this call created is logged, so Undo never removes one that existed.
        let result = blocking(move || {
            let existed = session.item_kinds(&[target.clone()])?[0] != ItemKind::Missing;
            session.make_directory(&target).map(|()| !existed)
        })
        .await;
        match result {
            Ok(created) => {
                if created {
                    self.record(&site, format!("New folder {name}"), vec![Operation::CreateFolder(path)]);
                }
                self.reload().await;
            }
            Err(error) => self.set_error(error.to_string()),
        }
    }

    pub async fn rename_selected(self: &Rc<Self>, new_name: &str) {
        let Some(item) = self.selected_items().into_iter().next() else { return };
        let name = new_name.trim().to_string();
        // Search results show paths below the searched folder; the rename is of the last part.
        if !self.is_connected() || !self.valid_entry_name(&name) || name == remote_path::name(&item.path) {
            return;
        }
        let target = remote_path::join(&remote_path::parent(&item.path), &name);
        let session = self.session();
        let site = self.journal.borrow().site.clone();
        let (source, renamed) = (item.path.clone(), target.clone());
        match blocking(move || session.rename(&source, &renamed)).await {
            Ok(()) => {
                self.record(
                    &site,
                    format!("Rename {} to {name}", remote_path::name(&item.path)),
                    vec![Operation::Rename { from: item.path.clone(), to: target.clone() }],
                );
                if let Some(search) = self.search.borrow_mut().as_mut() {
                    let prefix = format!("{}/", search.root.trim_end_matches('/'));
                    for found in search.items.iter_mut().filter(|i| i.path == item.path) {
                        found.name = target.strip_prefix(&prefix).unwrap_or(&target).to_string();
                        found.path = target.clone();
                    }
                    self.selection.borrow_mut().clear();
                }
                self.reload().await;
            }
            Err(error) => self.set_error(error.to_string()),
        }
    }

    /// The selection with its modes from the listing for the Permissions dialog; symbolic links
    /// are left out (chmod would change their targets) and counted.
    pub fn permission_targets(&self) -> (Vec<permissions::Target>, usize) {
        let mut targets = Vec::new();
        let mut skipped = 0;
        for item in self.selected_items() {
            if item.is_symlink || item.permissions.starts_with('l') {
                skipped += 1;
                continue;
            }
            if let Some(mode) = permissions::parse_symbolic(&item.permissions) {
                targets.push(permissions::Target { path: item.path, mode, is_directory: item.is_directory });
            }
        }
        (targets, skipped)
    }

    /// Changes the permissions of the targets (chmod) and logs the changes as one Undo step.
    pub async fn change_permissions(self: &Rc<Self>, targets: Vec<permissions::Target>, mode: u32) {
        if !self.is_connected() || targets.is_empty() {
            return;
        }
        let session = self.session();
        let site = self.journal.borrow().site.clone();
        let wanted: Vec<(String, u32)> = targets.iter().map(|t| (t.path.clone(), mode)).collect();
        let worker = session.clone();
        match blocking(move || worker.change_modes(&wanted)).await {
            Ok(outcomes) => {
                let mut changes = Vec::new();
                let mut errors = Vec::new();
                for (target, outcome) in targets.iter().zip(outcomes) {
                    match outcome {
                        Err(reason) => errors.push(format!("{}: {}", remote_path::name(&target.path), reason.trim())),
                        Ok(()) if target.mode != mode => {
                            changes.push(ModeChange { path: target.path.clone(), from: target.mode, to: mode });
                        }
                        Ok(()) => {}
                    }
                }
                let title = match targets.as_slice() {
                    [one] => format!("Permissions of {} to {}", remote_path::name(&one.path), permissions::octal(mode)),
                    _ => format!("Permissions of {} items to {}", targets.len(), permissions::octal(mode)),
                };
                self.record(&site, title, vec![Operation::ChangeMode(changes)]);
                if !Arc::ptr_eq(&session, &self.session()) {
                    return;
                }
                self.refresh().await;
                if !errors.is_empty() {
                    self.set_error(format!("Some permissions were not changed:
{}", errors.join("
")));
                }
            }
            Err(error) => self.set_error(error.to_string()),
        }
    }

    /// Renames the previewed items (batch rename) and logs every rename made as one Undo step.
    pub async fn rename_batch(self: &Rc<Self>, rows: Vec<PreviewRow>) {
        if !self.is_connected() || !rows.iter().any(PreviewRow::will_rename) {
            return;
        }
        let session = self.session();
        let site = self.journal.borrow().site.clone();
        let tag = crate::site::new_id().replace('-', "")[..8].to_lowercase();
        let worker = session.clone();
        let outcome = blocking(move || {
            batch_rename::execute(&rows, &tag, |batch| match worker.rename_many(batch) {
                Ok(results) => results,
                Err(error) => batch.iter().map(|_| Err(error.to_string())).collect(),
            })
        })
        .await;
        if !outcome.renamed.is_empty() && Arc::ptr_eq(&session, &self.session()) {
            let title = if outcome.count == 1 { "Rename 1 item".to_string() } else { format!("Rename {} items", outcome.count) };
            let operations =
                outcome.renamed.iter().map(|(from, to)| Operation::Rename { from: from.clone(), to: to.clone() }).collect();
            self.record(&site, title, operations);
        }
        if !Arc::ptr_eq(&session, &self.session()) {
            return;
        }
        // Search results are listed by the old names; search again.
        self.refresh().await;
        if !outcome.errors.is_empty() {
            self.set_error(format!("Some items were not renamed:\n{}", outcome.errors.join("\n")));
        }
    }

    /// Moves the selection to the server trash (items already in the trash are deleted for good).
    pub async fn delete_selected(self: &Rc<Self>) {
        let targets = self.selected_items();
        if !self.is_connected() || targets.is_empty() {
            return;
        }
        let session = self.session();
        let paths: Vec<String> = targets.iter().map(|i| i.path.clone()).collect();
        let title = match targets.as_slice() {
            [one] => format!("Delete {}", remote_path::name(&one.path)),
            _ => format!("Delete {} items", targets.len()),
        };
        let errors = self.trash_paths(&session, paths, title).await;
        if !errors.is_empty() {
            self.set_error(errors.join("\n"));
        }
        // Refresh even after a partial failure so already-deleted items disappear.
        if !Arc::ptr_eq(&session, &self.session()) {
            return;
        }
        let error = self.error.borrow().clone();
        self.reload().await;
        if error.is_some() && self.error.borrow().is_none() {
            *self.error.borrow_mut() = error;
        }
    }

    /// Sends `paths` to the server trash in one call and logs the batch as one Undo step;
    /// shared by Delete and approved Ctrl+K plans. Returns the failures; deleted items also
    /// leave the shown search results. The caller refreshes the listing.
    pub async fn trash_paths(self: &Rc<Self>, session: &Arc<SshSession>, paths: Vec<String>, title: String) -> Vec<String> {
        if paths.is_empty() {
            return Vec::new();
        }
        let site = self.journal.borrow().site.clone();
        let (worker, sent) = (session.clone(), paths.clone());
        let outcomes = match blocking(move || worker.move_to_trash(&sent)).await {
            Ok(outcomes) => outcomes,
            Err(error) => return vec![error.to_string()],
        };
        let gone: Vec<String> = paths
            .iter()
            .zip(&outcomes)
            .filter(|(_, o)| !matches!(o, TrashOutcome::Failed(_)))
            .map(|(p, _)| p.clone())
            .collect();
        if let Some(search) = self.search.borrow_mut().as_mut() {
            // Items inside a deleted folder are gone too.
            search.items.retain(|i| !gone.iter().any(|g| i.path == *g || i.path.starts_with(&format!("{g}/"))));
        }
        let (items, errors) = journal::trashed_items(&paths, outcomes);
        if Arc::ptr_eq(session, &self.session()) {
            self.record(&site, title, vec![Operation::Trash(items)]);
        }
        errors
    }

    /// Logs a change made on `site` (the journal's site when the change started).
    fn record(&self, site: &Option<String>, title: String, operations: Vec<Operation>) {
        let mut journal = self.journal.borrow_mut();
        if journal.site == *site && site.is_some() {
            journal.record(title, operations);
        }
        drop(journal);
        self.notify();
    }

    /// Logs a file replaced on the server whose old content was kept as `version`, when the
    /// change happened on this panel's site (any connection to it: the panel's, or a temporary
    /// one of Send to Servers).
    pub fn record_overwrite(&self, session: &Arc<SshSession>, path: &str, version: String) {
        let site = session.profile().map(|p| p.id);
        if site.is_none() || self.journal.borrow().site != site {
            return;
        }
        let title = format!("Replace {}", remote_path::name(path));
        self.record(&site, title, vec![Operation::Overwrite { path: path.to_string(), version }]);
    }

    /// Puts a saved version of `path` back (the current content becomes a version itself) and
    /// logs it, so Undo returns to the content before the restore.
    pub async fn restore_version(self: &Rc<Self>, path: String, version: String) -> bool {
        if !self.is_connected() {
            return false;
        }
        let session = self.session();
        let site = self.journal.borrow().site.clone();
        let (worker, file) = (session.clone(), path.clone());
        let result = blocking(move || worker.restore_version(&version, &file)).await;
        match result {
            Ok(saved) => {
                if let Some(saved) = saved {
                    let title = format!("Restore version of {}", remote_path::name(&path));
                    self.record(&site, title, vec![Operation::Overwrite { path, version: saved }]);
                }
                if Arc::ptr_eq(&session, &self.session()) {
                    self.refresh().await;
                }
                true
            }
            Err(error) => {
                self.set_error(error.to_string());
                false
            }
        }
    }

    /// Whether Undo has something to reverse right now.
    pub fn can_undo(&self) -> bool {
        self.is_connected() && !self.undoing.get() && self.journal.borrow().last().is_some()
    }

    /// Reverses the newest logged change, then shows the folder (or search results) again.
    pub async fn undo_last(self: &Rc<Self>) {
        if !self.can_undo() {
            return;
        }
        let Some(entry) = self.journal.borrow().last().cloned() else { return };
        let site = self.journal.borrow().site.clone();
        let session = self.session();
        self.undoing.set(true);
        self.notify();
        let worker = session.clone();
        let undone = entry.clone();
        let result = blocking(move || journal::undo(&worker, &undone)).await;
        self.undoing.set(false);
        if self.journal.borrow().site == site {
            self.journal.borrow_mut().finish_undo(entry.id, result.remaining);
        }
        self.notify();
        if !Arc::ptr_eq(&session, &self.session()) {
            return;
        }
        self.refresh().await;
        if !result.errors.is_empty() {
            self.set_error(format!("Undo of “{}” was incomplete:\n{}", entry.title, result.errors.join("\n")));
        }
    }

    /// Permanently deletes the server trash; logged deletes can then no longer be undone.
    pub async fn empty_trash(self: &Rc<Self>) {
        if !self.is_connected() {
            return;
        }
        let session = self.session();
        let site = self.journal.borrow().site.clone();
        let worker = session.clone();
        match blocking(move || worker.empty_trash()).await {
            Ok(()) => {
                if self.journal.borrow().site == site {
                    self.journal.borrow_mut().forget_trash();
                }
                self.notify();
                if !Arc::ptr_eq(&session, &self.session()) {
                    return;
                }
                let trash = self.home.borrow().as_ref().map(|h| remote_path::join(h, crate::ssh::TRASH_FOLDER));
                let path = self.current_path();
                match trash {
                    Some(trash) if path == trash || path.starts_with(&format!("{trash}/")) => {
                        let home = self.home.borrow().clone().unwrap_or_default();
                        self.navigate(&home).await;
                    }
                    _ => self.refresh().await,
                }
            }
            Err(error) => self.set_error(error.to_string()),
        }
    }

    fn valid_entry_name(&self, name: &str) -> bool {
        if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
            self.set_error("Enter a single file or folder name without /; . and .. are not valid names.");
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::run_local;
    use crate::process::ProcessResult;
    use crate::ssh::tests::{listing, password_profile, profile, scripted_server, Stub};
    use std::sync::{Arc as SyncArc, Mutex};

    fn model_for(stub: &Stub) -> Rc<RemotePanelModel> {
        let stub = stub.clone();
        RemotePanelModel::new(Box::new(move || stub.session()))
    }

    #[test]
    fn connects_to_home_and_lists_it() {
        let stub = scripted_server(&[], &[]);
        run_local(async {
            let model = model_for(&stub);
            model.connect(profile(), None).await;
            assert_eq!(*model.state.borrow(), ConnectionState::Connected);
            assert_eq!(model.current_path(), "/home/test");
            let names: Vec<String> = model.visible_items().into_iter().map(|i| i.name).collect();
            assert_eq!(names, ["..", "file.txt"]);
        });
    }

    #[test]
    fn search_results_replace_the_folder_until_going_back() {
        let stub = Stub::new(|_, args| {
            if args.iter().any(|a| a.contains("stscp-trash\"; b=")) {
                return ProcessResult::new(0, "t/home/test/.stscp-trash/b/1\n", "");
            }
            if args.contains(&"'/bin/sh'".to_string()) && args.contains(&"'-size'".to_string()) {
                let lines = "-rw-r--r-- 1 0 0 700000000 Nov 21 10:15 /home/test/iso/big.iso\n\
                             -rw-r--r-- 1 0 0 900000000 Nov 21 11:00 /home/test/backup.tar\n";
                return ProcessResult::new(0, lines, "");
            }
            if args.contains(&"'/bin/ls'".to_string()) {
                return ProcessResult::new(0, &listing("file.txt"), "");
            }
            ProcessResult::new(0, "/home/test\n", "")
        });
        run_local(async {
            let model = model_for(&stub);
            model.connect(profile(), None).await;
            let mut query = FindQuery::new("/home/test");
            query.larger_than_bytes = Some(500 << 20);
            model.run_search(query, "big files".into(), 100).await;
            let names: Vec<(String, String)> =
                model.visible_items().into_iter().map(|i| (i.name, i.path)).collect();
            assert_eq!(
                names,
                [
                    ("..".to_string(), "/home/test".to_string()),
                    ("backup.tar".into(), "/home/test/backup.tar".into()),
                    ("iso/big.iso".into(), "/home/test/iso/big.iso".into()),
                ]
            );
            model.selection.borrow_mut().insert("/home/test/iso/big.iso".into());
            // A reload of the folder underneath keeps the results and their selection.
            model.reload().await;
            assert!(model.is_showing_search());
            assert_eq!(model.selected_items().len(), 1);
            model.delete_selected().await;
            assert_eq!(model.visible_items().len(), 2);
            let entry = model.journal.borrow().last().cloned().unwrap();
            assert_eq!(entry.title, "Delete big.iso");
            assert_eq!(
                entry.operations,
                [Operation::Trash(vec![journal::TrashedItem {
                    original: "/home/test/iso/big.iso".into(),
                    trashed: "/home/test/.stscp-trash/b/1/big.iso".into(),
                }])]
            );
            assert!(model.can_undo());

            let back = model.visible_items().remove(0);
            model.open(&back).await;
            assert!(!model.is_showing_search());
            assert_eq!(model.current_path(), "/home/test");
            let names: Vec<String> = model.visible_items().into_iter().map(|i| i.name).collect();
            assert_eq!(names, ["..", "file.txt"]);
        });
    }

    #[test]
    fn failed_navigation_returns_to_previous_folder() {
        let stub = scripted_server(&[], &[]);
        run_local(async {
            let model = model_for(&stub);
            model.connect(profile(), None).await;
            model.navigate("/missing").await;
            assert_eq!(model.current_path(), "/home/test");
            assert_eq!(model.items.borrow().len(), 1);
            assert!(model.error.borrow().is_some());
        });
    }

    #[test]
    fn missing_home_fails_instead_of_navigating_to_root() {
        let stub = Stub::new(|_, args| {
            if args.iter().any(|a| a.contains("$HOME")) {
                return ProcessResult::new(0, "\n", "");
            }
            ProcessResult::new(0, "", "")
        });
        run_local(async {
            let model = model_for(&stub);
            model.connect(profile(), None).await;
            assert!(matches!(*model.state.borrow(), ConnectionState::Failed(_)));
        });
    }

    #[test]
    fn relative_initial_directory_and_entry_validation() {
        let stub = scripted_server(&[], &[]);
        run_local(async {
            let model = model_for(&stub);
            model.connect(SiteProfile { remote_path: "projects/../www".into(), ..profile() }, None).await;
            assert_eq!(model.current_path(), "/home/test/www");
            model.create_folder("a/b").await;
            assert!(model.error.borrow().is_some());
            *model.error.borrow_mut() = None;
            model.create_folder("..").await;
            assert!(model.error.borrow().is_some());
        });
        assert!(!stub.calls().iter().any(|c| c.arguments.contains(&"'/bin/mkdir'".to_string())));
    }

    #[test]
    fn remote_rename_reports_existing_target() {
        let stub = scripted_server(&["/home/test/taken"], &[]);
        run_local(async {
            let model = model_for(&stub);
            model.connect(profile(), None).await;
            model.selection.borrow_mut().insert("/home/test/file.txt".into());
            model.rename_selected("taken").await;
            assert!(model.error.borrow().as_deref().unwrap_or("").contains("already exists"));
        });
    }

    #[test]
    fn disconnect_invalidates_pending_listing() {
        let gate = SyncArc::new(Mutex::new(false));
        let g = gate.clone();
        let stub = Stub::new(move |_, args| {
            if args.contains(&"'/bin/ls'".to_string()) {
                while !*g.lock().unwrap() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                return ProcessResult::new(0, &listing("old.txt"), "");
            }
            ProcessResult::new(0, "/home/test\n", "")
        });
        run_local(async {
            let model = model_for(&stub);
            *gate.lock().unwrap() = true;
            model.connect(profile(), None).await;
            *gate.lock().unwrap() = false;
            let pending = {
                let model = model.clone();
                gtk::glib::spawn_future_local(async move { model.reload().await })
            };
            gtk::glib::timeout_future(std::time::Duration::from_millis(50)).await;
            model.disconnect().await;
            *gate.lock().unwrap() = true;
            assert!(pending.await.unwrap());
            assert_eq!(*model.state.borrow(), ConnectionState::Disconnected);
            assert!(model.items.borrow().is_empty());
            assert!(!model.busy.get());
        });
    }

    #[test]
    fn password_is_remembered_on_success_and_forgotten_on_failure() {
        let fail = SyncArc::new(Mutex::new(false));
        let f = fail.clone();
        let stub = Stub::new(move |_, args| {
            if args.contains(&"-M".to_string()) && *f.lock().unwrap() {
                return ProcessResult::new(255, "", "Permission denied");
            }
            ProcessResult::new(0, "/home/test\n", "")
        });
        let site = password_profile();
        run_local(async {
            let model = model_for(&stub);
            model.connect(site.clone(), Some("good".into())).await;
            assert_eq!(*model.state.borrow(), ConnectionState::Connected);
            assert_eq!(session_passwords::get(&site.id).as_deref(), Some("good"));

            *fail.lock().unwrap() = true;
            model.connect(site.clone(), Some("wrong".into())).await;
            assert!(matches!(*model.state.borrow(), ConnectionState::Failed(_)));
            assert_eq!(session_passwords::get(&site.id), None);
        });
    }

    #[test]
    fn batch_rename_swaps_names_on_a_real_shell_and_undo_swaps_them_back() {
        let root = std::env::temp_dir().join(format!("stscp-model-rename-{}", crate::site::new_id()));
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("a.txt"), "A").unwrap();
        std::fs::write(work.join("b.txt"), "B").unwrap();
        let home = root.clone();
        run_local(async {
            let model = RemotePanelModel::new(Box::new(move || crate::ssh::tests::local_shell(&home)));
            model.connect(profile(), None).await;
            assert!(model.is_connected(), "{:?}", model.state.borrow());
            model.navigate(&work.to_string_lossy()).await;
            let paths: Vec<String> = model.visible_items().iter().filter(|i| !i.is_parent).map(|i| i.path.clone()).collect();
            assert_eq!(paths.len(), 2);
            let mut rows = batch_rename::preview(&paths, &batch_rename::RenameRule::default(), &Default::default()).unwrap();
            rows[0].new_name = "b.txt".into();
            rows[1].new_name = "a.txt".into();
            model.rename_batch(rows).await;
            assert_eq!(*model.error.borrow(), None);
            assert_eq!(std::fs::read_to_string(work.join("a.txt")).unwrap(), "B");
            assert_eq!(model.journal.borrow().last().unwrap().title, "Rename 2 items");
            model.undo_last().await;
            assert_eq!(*model.error.borrow(), None);
            assert_eq!(std::fs::read_to_string(work.join("a.txt")).unwrap(), "A");
            assert_eq!(std::fs::read_to_string(work.join("b.txt")).unwrap(), "B");
            assert!(model.journal.borrow().last().is_none());
            let names: Vec<String> = std::fs::read_dir(&work).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(names.len(), 2, "{names:?}");
        });
        std::fs::remove_dir_all(&root).unwrap();
    }
}
