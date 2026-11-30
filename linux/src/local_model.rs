// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! State of the local panel (port of `LocalModels.swift`). File operations are quick and
//! run directly on the UI thread, as in the macOS build.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use crate::transfer_queue::TrashFn;
use crate::sorting::{sort_items, Day, SortOrder, Sortable};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LocalFileItem {
    pub path: PathBuf,
    pub name: String,
    pub is_directory: bool,
    pub is_symlink: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub kind: String,
    pub is_parent: bool,
}

impl LocalFileItem {
    pub fn id(&self) -> String {
        let path = self.path.to_string_lossy();
        if self.is_parent {
            format!("parent::{path}")
        } else {
            path.into_owned()
        }
    }
}

impl Sortable for LocalFileItem {
    fn sort_name(&self) -> &str {
        &self.name
    }
    fn sort_is_directory(&self) -> bool {
        self.is_directory
    }
    fn sort_size(&self) -> Option<u64> {
        self.size
    }
    fn sort_modified(&self, _: Day) -> Option<i64> {
        let modified = self.modified?;
        Some(match modified.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(after) => after.as_secs() as i64,
            Err(before) => -(before.duration().as_secs() as i64),
        })
    }
    fn sort_kind(&self) -> &str {
        &self.kind
    }
}

/// A human-readable type ("Plain text document", "Folder"), as Finder's Kind column.
pub fn kind_description(name: &str, is_directory: bool) -> String {
    if is_directory {
        return "Folder".into();
    }
    let (content_type, _) = gtk::gio::content_type_guess(Some(name), &[]);
    gtk::gio::content_type_get_description(&content_type).to_string()
}

pub struct LocalPanelModel {
    pub current: RefCell<PathBuf>,
    pub items: RefCell<Vec<LocalFileItem>>,
    pub selection: RefCell<HashSet<String>>,
    pub query: RefCell<String>,
    pub show_hidden: Cell<bool>,
    pub sort: Cell<SortOrder>,
    pub error: RefCell<Option<String>>,
    trash: TrashFn,
    listeners: RefCell<Vec<Rc<dyn Fn()>>>,
}

impl LocalPanelModel {
    pub fn new(path: PathBuf, trash: TrashFn) -> Rc<Self> {
        let model = Rc::new(Self {
            current: RefCell::new(path),
            items: RefCell::new(Vec::new()),
            selection: RefCell::new(HashSet::new()),
            query: RefCell::new(String::new()),
            show_hidden: Cell::new(false),
            sort: Cell::new(SortOrder::default()),
            error: RefCell::new(None),
            trash,
            listeners: RefCell::new(Vec::new()),
        });
        model.reload();
        model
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

    fn set_error(&self, message: impl Into<String>) {
        *self.error.borrow_mut() = Some(message.into());
        self.notify();
    }

    pub fn current(&self) -> PathBuf {
        self.current.borrow().clone()
    }

    fn parent_item(&self) -> Option<LocalFileItem> {
        let current = self.current();
        let parent = current.parent()?;
        Some(LocalFileItem {
            path: parent.to_path_buf(),
            name: "..".into(),
            is_directory: true,
            is_symlink: false,
            size: None,
            modified: None,
            kind: "Parent folder".into(),
            is_parent: true,
        })
    }

    pub fn visible_items(&self) -> Vec<LocalFileItem> {
        let query = self.query.borrow().trim().to_lowercase();
        let mut result: Vec<LocalFileItem> = self.parent_item().into_iter().collect();
        result.extend(
            self.items.borrow().iter().filter(|i| query.is_empty() || i.name.to_lowercase().contains(&query)).cloned(),
        );
        result
    }

    /// Reorders the listing by a column without re-reading the folder.
    pub fn set_sort(&self, order: SortOrder) {
        if self.sort.replace(order) == order {
            return;
        }
        sort_items(&mut self.items.borrow_mut(), order);
        self.notify();
    }

    pub fn selected_items(&self) -> Vec<LocalFileItem> {
        let selection = self.selection.borrow();
        self.visible_items().into_iter().filter(|i| !i.is_parent && selection.contains(&i.id())).collect()
    }

    pub fn reload(&self) -> bool {
        let current = self.current();
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) => {
                self.items.borrow_mut().clear();
                self.selection.borrow_mut().clear();
                self.set_error(format!("Cannot read {}: {error}", current.display()));
                return false;
            }
        };
        let show_hidden = self.show_hidden.get();
        let mut items: Vec<LocalFileItem> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !show_hidden && name.starts_with('.') {
                    return None;
                }
                let path = entry.path();
                let link = fs::symlink_metadata(&path).ok()?;
                // Follow links so linked folders open as folders; dangling links show as files.
                let meta = fs::metadata(&path).unwrap_or_else(|_| link.clone());
                let is_directory = meta.is_dir();
                Some(LocalFileItem {
                    kind: kind_description(&name, is_directory),
                    size: (!is_directory).then(|| meta.len()),
                    modified: meta.modified().ok(),
                    is_symlink: link.file_type().is_symlink(),
                    path,
                    name,
                    is_directory,
                    is_parent: false,
                })
            })
            .collect();
        sort_items(&mut items, self.sort.get());
        let ids: HashSet<String> = items.iter().map(LocalFileItem::id).collect();
        self.selection.borrow_mut().retain(|id| ids.contains(id));
        *self.items.borrow_mut() = items;
        self.notify();
        true
    }

    pub fn navigate(&self, path: &Path) {
        if !path.is_dir() {
            self.set_error(format!("{} is not a folder.", path.display()));
            return;
        }
        let previous = self.current();
        let target = normalize(path);
        *self.current.borrow_mut() = target.clone();
        self.selection.borrow_mut().clear();
        self.query.borrow_mut().clear();
        // An unreadable folder must not strand the panel on an empty listing.
        if !self.reload() && target != previous {
            let error = self.error.borrow().clone();
            *self.current.borrow_mut() = previous;
            self.reload();
            if error.is_some() {
                *self.error.borrow_mut() = error;
                self.notify();
            }
        }
    }

    pub fn go_parent(&self) {
        if let Some(parent) = self.current().parent() {
            self.navigate(&parent.to_path_buf());
        }
    }

    pub fn go_home(&self) {
        self.navigate(&gtk::glib::home_dir());
    }

    /// XDG special folders (localized names such as `~/Pulpit`), falling back to the English name.
    pub fn go_special(&self, directory: gtk::glib::UserDirectory, fallback: &str) {
        let path = gtk::glib::user_special_dir(directory).unwrap_or_else(|| gtk::glib::home_dir().join(fallback));
        self.navigate(&path);
    }

    pub fn create_folder(&self, name: &str) {
        let Some(name) = self.sanitized_name(name, "New Folder") else { return };
        let target = available_path(&self.current().join(name));
        match fs::create_dir(&target) {
            Ok(()) => {
                self.reload();
            }
            Err(error) => self.set_error(format!("Cannot create folder: {error}")),
        }
    }

    pub fn rename_selected(&self, new_name: &str) {
        let Some(item) = self.selected_items().into_iter().next() else { return };
        let Some(name) = self.sanitized_name(new_name, &item.name) else { return };
        if name == item.name {
            return;
        }
        let target = item.path.with_file_name(&name);
        // On case-insensitive file systems "a.txt" -> "A.txt" finds the item itself; keep the name.
        let destination = if same_file(&item.path, &target) { target } else { available_path(&target) };
        match fs::rename(&item.path, &destination) {
            Ok(()) => {
                self.reload();
            }
            Err(error) => self.set_error(format!("Cannot rename {}: {error}", item.name)),
        }
    }

    /// The selection with its current modes for the Permissions dialog; symbolic links are left
    /// out (chmod would change their targets) and counted.
    pub fn permission_targets(&self) -> (Vec<crate::permissions::Target>, usize) {
        use std::os::unix::fs::PermissionsExt;
        let mut targets = Vec::new();
        let mut skipped = 0;
        for item in self.selected_items() {
            // `symlink_metadata` describes a link itself rather than its target.
            let Ok(metadata) = fs::symlink_metadata(&item.path) else { continue };
            if metadata.file_type().is_symlink() {
                skipped += 1;
                continue;
            }
            targets.push(crate::permissions::Target {
                path: item.path.to_string_lossy().into_owned(),
                mode: metadata.permissions().mode() & crate::permissions::MASK,
                is_directory: item.is_directory,
            });
        }
        (targets, skipped)
    }

    pub fn change_permissions(&self, targets: &[crate::permissions::Target], mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let mut errors = Vec::new();
        for target in targets {
            let permissions = fs::Permissions::from_mode(mode & crate::permissions::MASK);
            if let Err(error) = fs::set_permissions(&target.path, permissions) {
                let name = Path::new(&target.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                errors.push(format!("{name}: {error}"));
            }
        }
        self.reload();
        if !errors.is_empty() {
            self.set_error(format!("Some permissions were not changed:\n{}", errors.join("\n")));
        }
    }

    pub fn delete_selected(&self) {
        let targets = self.selected_items();
        if targets.is_empty() {
            return;
        }
        let mut failure = None;
        for item in &targets {
            if let Err(error) = (self.trash)(&item.path) {
                failure = Some(format!("Cannot move {} to Trash: {error}", item.name));
                break;
            }
        }
        // Refresh even after a partial failure so already-trashed items disappear.
        self.reload();
        if let Some(message) = failure {
            self.set_error(message);
        }
    }

    fn sanitized_name(&self, name: &str, fallback: &str) -> Option<String> {
        let trimmed = name.trim();
        if trimmed == "." || trimmed == ".." || trimmed.contains('\0') {
            self.set_error("Enter a file or folder name other than . or .. and without null characters.");
            return None;
        }
        Some(if trimmed.is_empty() { fallback.to_string() } else { trimmed.replace('/', "-") })
    }
}

/// Removes `.` and `..` components without resolving symlinks (like `standardizedFileURL`).
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            other => result.push(other),
        }
    }
    if result.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        result
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// `name 2.ext`, `name 3.ext`, ... for the first name not taken yet.
fn available_path(proposed: &Path) -> PathBuf {
    if fs::symlink_metadata(proposed).is_err() {
        return proposed.to_path_buf();
    }
    let directory = proposed.parent().unwrap_or(Path::new("/"));
    let stem = proposed.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let extension = proposed.extension().map(|s| s.to_string_lossy().into_owned());
    for index in 2..=999 {
        let name = match &extension {
            Some(ext) => format!("{stem} {index}.{ext}"),
            None => format!("{stem} {index}"),
        };
        let candidate = directory.join(name);
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    directory.join(format!("{stem} {}", crate::site::new_id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stscp-local-{}", crate::site::new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn model(dir: &Path) -> Rc<LocalPanelModel> {
        LocalPanelModel::new(dir.to_path_buf(), Rc::new(|p: &Path| fs::remove_file(p).map_err(|e| e.to_string())))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn local_rename_to_same_name_does_nothing() {
        let dir = temp_dir();
        fs::write(dir.join("example.txt"), "content").unwrap();
        let model = model(&dir);
        model.selection.borrow_mut().insert(dir.join("example.txt").to_string_lossy().into_owned());
        model.rename_selected("example.txt");
        assert_eq!(names(&dir), ["example.txt"]);
        assert!(model.error.borrow().is_none());
        model.create_folder("..");
        assert!(model.error.borrow().is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rename_and_new_folder_avoid_existing_names() {
        let dir = temp_dir();
        fs::write(dir.join("a.txt"), "").unwrap();
        fs::write(dir.join("b.txt"), "").unwrap();
        let model = model(&dir);
        model.selection.borrow_mut().insert(dir.join("a.txt").to_string_lossy().into_owned());
        model.rename_selected("b.txt");
        model.create_folder("");
        model.create_folder("x/y");
        assert_eq!(names(&dir), ["New Folder", "b 2.txt", "b.txt", "x-y"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lists_folders_first_hides_dotfiles_and_filters() {
        let dir = temp_dir();
        fs::write(dir.join("file10"), "").unwrap();
        fs::write(dir.join("file2"), "").unwrap();
        fs::write(dir.join(".hidden"), "").unwrap();
        fs::create_dir(dir.join("zdir")).unwrap();
        let model = model(&dir);
        let listed: Vec<String> = model.visible_items().into_iter().map(|i| i.name).collect();
        assert_eq!(listed, ["..", "zdir", "file2", "file10"]);
        *model.query.borrow_mut() = "FILE1".into();
        let filtered: Vec<String> = model.visible_items().into_iter().map(|i| i.name).collect();
        assert_eq!(filtered, ["..", "file10"]);
        model.show_hidden.set(true);
        model.reload();
        assert!(model.items.borrow().iter().any(|i| i.name == ".hidden"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_navigation_keeps_current_folder() {
        let dir = temp_dir();
        let model = model(&dir);
        model.navigate(&dir.join("missing"));
        assert_eq!(model.current(), dir);
        assert!(model.error.borrow().is_some());
        fs::remove_dir_all(dir).unwrap();
    }
}
