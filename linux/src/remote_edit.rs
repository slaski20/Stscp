// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Editing a remote file in the editor from Settings (F4; port of `RemoteEdit.swift`). The file is
//! downloaded into a private folder, and every save in the editor uploads it back. Before an
//! upload the server copy is checked: if someone else changed it since it was downloaded (or last
//! uploaded), the user decides. The window polls the copies; this module holds their state.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Size and modification time (seconds) of the server copy.
pub type RemoteStamp = (u64, i64);

#[derive(Debug)]
pub struct EditedFile {
    pub remote_path: String,
    pub local: PathBuf,
    /// The server copy as Stscp last saw it (download or own upload).
    pub remote_stamp: Option<RemoteStamp>,
    /// Local modification time and size when last looked at.
    seen: Option<(SystemTime, u64)>,
    /// Content last downloaded or uploaded.
    synced: u64,
}

fn local_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn content_hash(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(hasher.finish())
}

impl EditedFile {
    pub fn new(remote_path: &str, local: PathBuf, remote_stamp: Option<RemoteStamp>) -> Self {
        Self {
            remote_path: remote_path.to_string(),
            seen: local_stamp(&local),
            synced: content_hash(&local).unwrap_or(0),
            local,
            remote_stamp,
        }
    }

    /// The folder Stscp made for the copy (removed when editing ends).
    pub fn folder(&self) -> Option<&Path> {
        self.local.parent()
    }

    /// New content saved since the last sync: its hash, to pass to `mark_synced` after the upload.
    /// Saving without changes (or touching the file) does not count.
    pub fn saved_changes(&mut self) -> Option<u64> {
        let now = local_stamp(&self.local)?;
        if self.seen == Some(now) {
            return None;
        }
        self.seen = Some(now);
        let hash = content_hash(&self.local)?;
        (hash != self.synced).then_some(hash)
    }

    pub fn mark_synced(&mut self, hash: u64, remote_stamp: Option<RemoteStamp>) {
        self.synced = hash;
        self.remote_stamp = remote_stamp;
    }

    /// Whether the server copy changed behind Stscp's back (an unknown stamp counts as unchanged).
    pub fn changed_on_server(&self, now: Option<RemoteStamp>) -> bool {
        matches!((self.remote_stamp, now), (Some(before), Some(now)) if before != now)
    }

    /// Deletes the local copy and its private folder.
    pub fn remove_copy(&self) {
        if let Some(folder) = self.folder() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_changes_count_and_server_changes_are_noticed() {
        let dir = std::env::temp_dir().join(format!("stscp-edit-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app.conf");
        std::fs::write(&file, "a = 1\n").unwrap();
        let mut edit = EditedFile::new("/etc/app.conf", file.clone(), Some((6, 100)));
        assert_eq!(edit.saved_changes(), None);
        // Same content written again (a new modification time) is not a change.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, "a = 1\n").unwrap();
        filetime_bump(&file);
        assert_eq!(edit.saved_changes(), None);
        std::fs::write(&file, "a = 2\n").unwrap();
        filetime_bump(&file);
        let hash = edit.saved_changes().expect("a change");
        assert!(!edit.changed_on_server(Some((6, 100))));
        assert!(edit.changed_on_server(Some((6, 101))));
        assert!(!edit.changed_on_server(None));
        edit.mark_synced(hash, Some((6, 200)));
        assert_eq!(edit.remote_stamp, Some((6, 200)));
        assert_eq!(edit.saved_changes(), None);
        edit.remove_copy();
        assert!(!dir.exists());
    }

    /// Some file systems keep coarse times; make each write visibly newer.
    fn filetime_bump(path: &Path) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(rand_offset());
        file.set_modified(later).unwrap();
    }

    fn rand_offset() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(10);
        NEXT.fetch_add(10, Ordering::Relaxed)
    }
}
