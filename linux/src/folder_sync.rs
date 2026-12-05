// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Comparing a local folder with a remote one and planning a synchronization (port of
//! `FolderSync.swift`). Both sides are listed recursively (`list_local` here, `list_tree` on the
//! server); each path gets a status, and the chosen direction turns statuses into actions.
//! Nothing runs here: the window shows the plan, and only after the user confirms are the
//! transfers queued and the deletes sent to the trash (the server trash on the server).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::ai_exclusions::glob;
pub use crate::ssh::TreeEntry;

/// How many items each side may have; larger folders cannot be synchronized safely, since an
/// item missing from a cut-off listing would look deleted.
pub const LIST_LIMIT: usize = 20_000;

/// Times closer than this count as equal (FAT disks keep 2-second times).
pub const TIME_TOLERANCE: i64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Same,
    LocalOnly,
    RemoteOnly,
    LocalNewer,
    RemoteNewer,
    /// Same modification time but another size.
    Differs,
    /// A file on one side, a folder on the other.
    KindMismatch,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Same => "Identical",
            Self::LocalOnly => "Only on this computer",
            Self::RemoteOnly => "Only on the server",
            Self::LocalNewer => "Newer on this computer",
            Self::RemoteNewer => "Newer on the server",
            Self::Differs => "Different size, same time",
            Self::KindMismatch => "File on one side, folder on the other",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncDirection {
    /// This computer → server.
    #[default]
    Upload,
    /// Server → this computer.
    Download,
    /// Newer wins, nothing is deleted.
    Both,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Upload,
    Download,
    DeleteRemote,
    DeleteLocal,
    /// Transferred or deleted together with the folder named.
    WithFolder(String),
    Skip(String),
    None,
}

impl Action {
    pub fn symbol(&self) -> &'static str {
        match self {
            Self::Upload => "→",
            Self::Download => "←",
            Self::DeleteRemote | Self::DeleteLocal => "✕",
            Self::WithFolder(_) => "·",
            Self::Skip(_) => "!",
            Self::None => "=",
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Upload => "Upload".into(),
            Self::Download => "Download".into(),
            Self::DeleteRemote => "Delete on the server (to the server trash)".into(),
            Self::DeleteLocal => "Delete on this computer (to the Trash)".into(),
            Self::WithFolder(folder) => format!("With folder {folder}"),
            Self::Skip(reason) => format!("Skipped: {reason}"),
            Self::None => "Nothing to do".into(),
        }
    }
}

/// One path found on either side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Relative to both compared folders, `/`-separated.
    pub path: String,
    pub status: Status,
    pub local: Option<TreeEntry>,
    pub remote: Option<TreeEntry>,
    /// The nearest folder above that exists on one side only or is a file on the other: the
    /// row goes (or stays) with it.
    pub inside: Option<String>,
}

impl Row {
    pub fn is_directory(&self) -> bool {
        self.local.as_ref().or(self.remote.as_ref()).is_some_and(|e| e.is_directory)
    }

    /// What the plan does with this row.
    pub fn action(&self, direction: SyncDirection, delete_extra: bool) -> Action {
        if let Some(folder) = &self.inside {
            return Action::WithFolder(folder.clone());
        }
        let one_way = direction != SyncDirection::Both;
        match (self.status, direction) {
            (Status::Same, _) => Action::None,
            (Status::KindMismatch, _) => Action::Skip("a file on one side, a folder on the other".into()),
            (Status::LocalOnly, SyncDirection::Upload | SyncDirection::Both) => Action::Upload,
            (Status::RemoteOnly, SyncDirection::Download | SyncDirection::Both) => Action::Download,
            (Status::LocalOnly, _) if delete_extra && one_way => Action::DeleteLocal,
            (Status::RemoteOnly, _) if delete_extra && one_way => Action::DeleteRemote,
            (Status::LocalOnly, _) => Action::Skip("only on this computer".into()),
            (Status::RemoteOnly, _) => Action::Skip("only on the server".into()),
            (Status::LocalNewer | Status::Differs, SyncDirection::Upload) => Action::Upload,
            (Status::RemoteNewer | Status::Differs, SyncDirection::Download) => Action::Download,
            (Status::LocalNewer, SyncDirection::Both) => Action::Upload,
            (Status::RemoteNewer, SyncDirection::Both) => Action::Download,
            (Status::RemoteNewer, _) => Action::Skip("newer on the server".into()),
            (Status::LocalNewer, _) => Action::Skip("newer on this computer".into()),
            (Status::Differs, _) => Action::Skip("same time, different size: choose a direction".into()),
        }
    }
}

/// Lists `root` like `list_tree` does on the server: files and folders only (links are left
/// out), `exclude` names skipped with their contents.
pub fn list_local(root: &Path, exclude: &[String], limit: usize) -> Result<(Vec<TreeEntry>, bool), String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder.", root.display()));
    }
    let mut entries = Vec::new();
    let mut folders = vec![(root.to_path_buf(), String::new())];
    while let Some((folder, relative)) = folders.pop() {
        let Ok(children) = std::fs::read_dir(&folder) else { continue };
        let mut children: Vec<_> = children.filter_map(|c| c.ok()).collect();
        children.sort_by_key(|c| c.file_name());
        for child in children {
            let name = child.file_name().to_string_lossy().into_owned();
            if exclude.iter().any(|pattern| glob(pattern, &name)) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(child.path()) else { continue };
            if !meta.is_file() && !meta.is_dir() {
                continue;
            }
            if entries.len() == limit {
                return Ok((entries, true));
            }
            let path = if relative.is_empty() { name } else { format!("{relative}/{name}") };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            entries.push(TreeEntry {
                path: path.clone(),
                is_directory: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified,
            });
            if meta.is_dir() {
                folders.push((child.path(), path));
            }
        }
    }
    Ok((entries, false))
}

/// Excluded names typed by the user: comma- or space-separated.
pub fn parse_exclude(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace()).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Pairs both listings by path, sorted so folders come right before their contents.
pub fn compare(local: Vec<TreeEntry>, remote: Vec<TreeEntry>) -> Vec<Row> {
    let mut paired: BTreeMap<String, (Option<TreeEntry>, Option<TreeEntry>)> = BTreeMap::new();
    for entry in local {
        let path = entry.path.clone();
        paired.entry(path).or_default().0 = Some(entry);
    }
    for entry in remote {
        let path = entry.path.clone();
        paired.entry(path).or_default().1 = Some(entry);
    }
    let mut rows: Vec<Row> = paired
        .into_iter()
        .map(|(path, (local, remote))| {
            let status = match (&local, &remote) {
                (Some(_), None) => Status::LocalOnly,
                (None, Some(_)) => Status::RemoteOnly,
                (Some(l), Some(r)) if l.is_directory != r.is_directory => Status::KindMismatch,
                (Some(l), Some(_)) if l.is_directory => Status::Same,
                (Some(l), Some(r)) => {
                    let difference = l.modified - r.modified;
                    if difference.abs() <= TIME_TOLERANCE {
                        if l.size == r.size { Status::Same } else { Status::Differs }
                    } else if difference > 0 {
                        Status::LocalNewer
                    } else {
                        Status::RemoteNewer
                    }
                }
                (None, None) => Status::Same,
            };
            Row { path, status, local, remote, inside: None }
        })
        .collect();
    // Contents of a one-sided (or mismatched) folder travel with it.
    let carriers: HashSet<String> = rows
        .iter()
        .filter(|r| {
            r.is_directory() && matches!(r.status, Status::LocalOnly | Status::RemoteOnly)
                || r.status == Status::KindMismatch
        })
        .map(|r| r.path.clone())
        .collect();
    for row in &mut rows {
        let mut parent = row.path.as_str();
        while let Some(index) = parent.rfind('/') {
            parent = &parent[..index];
            if carriers.contains(parent) {
                row.inside = Some(parent.to_string());
            }
        }
    }
    // Sort: a folder right before its contents (`a`, `a/b`, `a-b`).
    rows.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
    rows
}

/// One transfer of a synchronization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    /// Relative to both folders.
    pub path: String,
    pub is_directory: bool,
    /// Bytes of the source file (0 for folders), for the progress bar.
    pub size: u64,
}

/// What a synchronization would do, counted for the confirmation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub uploads: Vec<Transfer>,
    pub downloads: Vec<Transfer>,
    pub delete_remote: Vec<String>,
    pub delete_local: Vec<String>,
    /// Uploads and downloads that replace an existing file.
    pub replaced: usize,
    pub skipped: usize,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.uploads.is_empty() && self.downloads.is_empty() && self.delete_remote.is_empty() && self.delete_local.is_empty()
    }

    /// One line per kind of change, for the summary and the confirmation.
    pub fn summary(&self) -> Vec<String> {
        let count = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        let mut lines = Vec::new();
        if !self.uploads.is_empty() {
            lines.push(format!("Upload {}", count(self.uploads.len(), "item", "items")));
        }
        if !self.downloads.is_empty() {
            lines.push(format!("Download {}", count(self.downloads.len(), "item", "items")));
        }
        if self.replaced > 0 {
            lines.push(format!("{} replaced by the newer version", count(self.replaced, "file is", "files are")));
        }
        if !self.delete_remote.is_empty() {
            lines.push(format!(
                "Move {} on the server to the server trash (Undo brings them back)",
                count(self.delete_remote.len(), "item", "items")
            ));
        }
        if !self.delete_local.is_empty() {
            lines.push(format!("Move {} on this computer to the Trash", count(self.delete_local.len(), "item", "items")));
        }
        if self.skipped > 0 {
            lines.push(format!("Skip {}", count(self.skipped, "item", "items")));
        }
        if lines.is_empty() {
            lines.push("Nothing to do: the folders are in sync.".into());
        }
        lines
    }
}

pub fn plan(rows: &[Row], direction: SyncDirection, delete_extra: bool) -> Plan {
    let mut plan = Plan::default();
    for row in rows {
        let replaces = row.local.is_some() && row.remote.is_some();
        match row.action(direction, delete_extra) {
            Action::Upload => {
                let size = row.local.as_ref().map_or(0, |e| e.size);
                plan.uploads.push(Transfer { path: row.path.clone(), is_directory: row.is_directory(), size });
                plan.replaced += usize::from(replaces);
            }
            Action::Download => {
                let size = row.remote.as_ref().map_or(0, |e| e.size);
                plan.downloads.push(Transfer { path: row.path.clone(), is_directory: row.is_directory(), size });
                plan.replaced += usize::from(replaces);
            }
            Action::DeleteRemote => plan.delete_remote.push(row.path.clone()),
            Action::DeleteLocal => plan.delete_local.push(row.path.clone()),
            Action::Skip(_) => plan.skipped += 1,
            Action::WithFolder(_) | Action::None => {}
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, modified: i64) -> TreeEntry {
        TreeEntry { path: path.into(), is_directory: false, size, modified }
    }

    fn folder(path: &str) -> TreeEntry {
        TreeEntry { path: path.into(), is_directory: true, size: 0, modified: 0 }
    }

    fn sample() -> Vec<Row> {
        let local = vec![
            file("same.txt", 5, 1000),
            file("newer-here.txt", 5, 2000),
            file("older-here.txt", 5, 1000),
            file("size.txt", 5, 1000),
            folder("new"),
            file("new/a.txt", 1, 1),
            file("mixed", 1, 1),
            file("only-here.txt", 1, 1),
        ];
        let remote = vec![
            file("same.txt", 5, 1001),
            file("newer-here.txt", 5, 1000),
            file("older-here.txt", 5, 2000),
            file("size.txt", 6, 1000),
            folder("mixed"),
            file("mixed/x", 1, 1),
            folder("gone"),
            file("gone/b.txt", 1, 1),
        ];
        compare(local, remote)
    }

    fn status(rows: &[Row], path: &str) -> Status {
        rows.iter().find(|r| r.path == path).unwrap().status
    }

    #[test]
    fn statuses_and_folders_carrying_their_contents() {
        let rows = sample();
        assert_eq!(status(&rows, "same.txt"), Status::Same);
        assert_eq!(status(&rows, "newer-here.txt"), Status::LocalNewer);
        assert_eq!(status(&rows, "older-here.txt"), Status::RemoteNewer);
        assert_eq!(status(&rows, "size.txt"), Status::Differs);
        assert_eq!(status(&rows, "mixed"), Status::KindMismatch);
        assert_eq!(status(&rows, "new"), Status::LocalOnly);
        let inner = rows.iter().find(|r| r.path == "new/a.txt").unwrap();
        assert_eq!(inner.inside.as_deref(), Some("new"));
        assert_eq!(rows.iter().find(|r| r.path == "mixed/x").unwrap().inside.as_deref(), Some("mixed"));
        let order: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        let new = order.iter().position(|p| *p == "new").unwrap();
        assert_eq!(order[new + 1], "new/a.txt");
    }

    #[test]
    fn plans_follow_the_direction() {
        let rows = sample();
        let up = plan(&rows, SyncDirection::Upload, false);
        let names = |items: &[Transfer]| items.iter().map(|t| t.path.clone()).collect::<Vec<_>>();
        assert_eq!(names(&up.uploads), ["new", "newer-here.txt", "only-here.txt", "size.txt"]);
        assert!(up.downloads.is_empty() && up.delete_remote.is_empty());
        assert_eq!(up.replaced, 2);
        // older-here, mixed and gone are skipped.
        assert_eq!(up.skipped, 3);

        let mirror = plan(&rows, SyncDirection::Upload, true);
        assert_eq!(mirror.delete_remote, ["gone"]);

        let down = plan(&rows, SyncDirection::Download, true);
        assert_eq!(names(&down.downloads), ["gone", "older-here.txt", "size.txt"]);
        assert_eq!(down.delete_local, ["new", "only-here.txt"]);

        let both = plan(&rows, SyncDirection::Both, true);
        assert_eq!(names(&both.uploads), ["new", "newer-here.txt", "only-here.txt"]);
        assert_eq!(names(&both.downloads), ["gone", "older-here.txt"]);
        assert!(both.delete_local.is_empty() && both.delete_remote.is_empty());
        assert!(both.summary().iter().any(|l| l.starts_with("Skip 2")));
    }

    #[test]
    fn local_listing_skips_links_and_excluded_names() {
        let dir = std::env::temp_dir().join(format!("stscp-sync-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("keep/.git")).unwrap();
        std::fs::write(dir.join("keep/a.txt"), "abc").unwrap();
        std::fs::write(dir.join("keep/.git/config"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("keep/a.txt"), dir.join("link")).unwrap();
        let (entries, truncated) = list_local(&dir, &parse_exclude(".git, *.tmp"), 100).unwrap();
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["keep", "keep/a.txt"]);
        assert!(!truncated);
        assert_eq!(entries[1].size, 3);
        let (_, truncated) = list_local(&dir, &[], 1).unwrap();
        assert!(truncated);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_gnu_and_bsd_tree_listings() {
        let gnu = "d 4096 1700000000.25 docs\0f 12 1700000001.0000000000 docs/a b.txt\0";
        let (entries, truncated) = crate::ssh::parse_tree(gnu, 10);
        assert!(!truncated);
        assert_eq!(entries, vec![
            TreeEntry { path: "docs".into(), is_directory: true, size: 4096, modified: 1_700_000_000 },
            TreeEntry { path: "docs/a b.txt".into(), is_directory: false, size: 12, modified: 1_700_000_001 },
        ]);
        let bsd = "drwxr-xr-x 64 1700000000 ./docs\0-rw-r--r-- 12 1700000001 ./docs/a.txt\0";
        let (entries, _) = crate::ssh::parse_tree(bsd, 10);
        assert_eq!(entries[1].path, "docs/a.txt");
        assert!(entries[0].is_directory);
        let (entries, truncated) = crate::ssh::parse_tree(bsd, 1);
        assert_eq!((entries.len(), truncated), (1, true));
    }
}
