// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The operation log behind Undo (port of `OperationJournal.swift`). Every change stscp makes
//! on the server is recorded here: deletes (moved into the server trash), renames, new
//! folders and permission changes, whether they came from the panel, search results or an approved Ctrl+K plan.
//! Undo reverses the newest entry; what cannot be reversed stays in the log with the reason.

use crate::remote_path;
use crate::ssh::{RestoreOutcome, SshSession, TrashOutcome};

/// How many entries the log keeps; older ones drop off (their items stay in the server trash).
pub const MAX_ENTRIES: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashedItem {
    pub original: String,
    pub trashed: String,
}

/// A permission change (chmod); Undo sets `from` again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeChange {
    pub path: String,
    pub from: u32,
    pub to: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Trash(Vec<TrashedItem>),
    Rename { from: String, to: String },
    CreateFolder(String),
    ChangeMode(Vec<ModeChange>),
    /// A file on the server was replaced (upload, edit, restore); its previous content was saved
    /// as `version` (see `versions`). Undo puts that version back, saving the current content first.
    Overwrite { path: String, version: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalEntry {
    pub id: u64,
    /// What happened, e.g. “Delete 3 items” or “Plan: Delete folder old”.
    pub title: String,
    /// Local time, e.g. “14:05”.
    pub time: String,
    pub operations: Vec<Operation>,
}

impl JournalEntry {
    /// One line per changed path, for the log window.
    pub fn details(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for operation in &self.operations {
            match operation {
                Operation::Trash(items) => {
                    lines.extend(items.iter().map(|i| format!("{} → server trash", i.original)));
                }
                Operation::Rename { from, to } => lines.push(format!("{from} → {}", remote_path::name(to))),
                Operation::CreateFolder(path) => lines.push(format!("New folder {path}")),
                Operation::ChangeMode(changes) => lines.extend(changes.iter().map(|c| {
                    format!("{}: {} → {}", c.path, crate::permissions::octal(c.from), crate::permissions::octal(c.to))
                })),
                Operation::Overwrite { path, .. } => lines.push(format!("{path} replaced (previous version kept)")),
            }
        }
        lines
    }
}

/// The log for one site; the remote panel model keeps it and clears it when the site changes.
#[derive(Clone, Debug, Default)]
pub struct Journal {
    /// Site id the entries belong to; paths are only meaningful on that server.
    pub site: Option<String>,
    entries: Vec<JournalEntry>,
    next_id: u64,
}

impl Journal {
    /// Forgets the entries when switching to another site.
    pub fn bind(&mut self, site: &str) {
        if self.site.as_deref() != Some(site) {
            self.entries.clear();
            self.site = Some(site.to_string());
        }
    }

    pub fn entries(&self) -> &[JournalEntry] {
        &self.entries
    }

    pub fn last(&self) -> Option<&JournalEntry> {
        self.entries.last()
    }

    /// Adds an entry unless it changed nothing.
    pub fn record(&mut self, title: impl Into<String>, operations: Vec<Operation>) {
        let operations: Vec<Operation> = operations
            .into_iter()
            .filter(|o| match o {
                Operation::Trash(items) => !items.is_empty(),
                Operation::ChangeMode(changes) => !changes.is_empty(),
                _ => true,
            })
            .collect();
        if operations.is_empty() {
            return;
        }
        self.next_id += 1;
        self.entries.push(JournalEntry { id: self.next_id, title: title.into(), time: now(), operations });
        if self.entries.len() > MAX_ENTRIES {
            let extra = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..extra);
        }
    }

    /// Replaces the entry after an undo: removed when fully undone, otherwise what is left.
    pub fn finish_undo(&mut self, id: u64, remaining: Vec<Operation>) {
        let Some(index) = self.entries.iter().position(|e| e.id == id) else { return };
        if remaining.is_empty() {
            self.entries.remove(index);
        } else {
            self.entries[index].operations = remaining;
        }
    }

    /// After emptying the trash, deletes and overwrites (their versions lived there) can no longer be undone.
    pub fn forget_trash(&mut self) {
        for entry in &mut self.entries {
            entry.operations.retain(|o| !matches!(o, Operation::Trash(_) | Operation::Overwrite { .. }));
        }
        self.entries.retain(|e| !e.operations.is_empty());
    }
}

fn now() -> String {
    gtk::glib::DateTime::now_local()
        .ok()
        .and_then(|d| d.format("%H:%M").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Turns trash outcomes into the log operation plus error messages for the failures.
pub fn trashed_items(paths: &[String], outcomes: Vec<TrashOutcome>) -> (Vec<TrashedItem>, Vec<String>) {
    let mut items = Vec::new();
    let mut errors = Vec::new();
    for (path, outcome) in paths.iter().zip(outcomes) {
        match outcome {
            TrashOutcome::Trashed(trashed) => items.push(TrashedItem { original: path.clone(), trashed }),
            TrashOutcome::Removed => {}
            TrashOutcome::Failed(error) => errors.push(error),
        }
    }
    (items, errors)
}

pub struct UndoResult {
    /// Operations that could not be reversed; empty when the entry is fully undone.
    pub remaining: Vec<Operation>,
    pub errors: Vec<String>,
}

/// Reverses an entry's operations newest first. Blocking (SSH); run it through `background::blocking`.
/// Nothing is ever overwritten: an item whose original path is taken again stays in the trash.
pub fn undo(session: &SshSession, entry: &JournalEntry) -> UndoResult {
    let mut remaining = Vec::new();
    let mut errors = Vec::new();
    for operation in entry.operations.iter().rev() {
        match operation {
            Operation::Trash(items) => {
                let pairs: Vec<(String, String)> = items.iter().map(|i| (i.trashed.clone(), i.original.clone())).collect();
                match session.restore_from_trash(&pairs) {
                    Ok(outcomes) => {
                        let mut left = Vec::new();
                        for (item, outcome) in items.iter().zip(outcomes) {
                            match outcome {
                                RestoreOutcome::Restored => {}
                                RestoreOutcome::Missing => {
                                    errors.push(format!("{} is no longer in the server trash.", item.original));
                                }
                                RestoreOutcome::TargetExists => {
                                    errors.push(format!(
                                        "{} exists again, so the deleted item was left in the server trash ({}).",
                                        item.original, item.trashed
                                    ));
                                    left.push(item.clone());
                                }
                                RestoreOutcome::Failed(reason) => {
                                    errors.push(format!("Cannot restore {}: {}", item.original, reason.trim()));
                                    left.push(item.clone());
                                }
                            }
                        }
                        if !left.is_empty() {
                            remaining.push(Operation::Trash(left));
                        }
                    }
                    Err(error) => {
                        errors.push(error.to_string());
                        remaining.push(operation.clone());
                    }
                }
            }
            Operation::Rename { from, to } => {
                if let Err(error) = session.rename(to, from) {
                    errors.push(format!("Cannot rename {} back: {}", remote_path::name(to), error.to_string().trim()));
                    remaining.push(operation.clone());
                }
            }
            Operation::CreateFolder(path) => {
                if let Err(error) = session.remove_empty_directory(path) {
                    errors.push(error.to_string().trim().to_string());
                    remaining.push(operation.clone());
                }
            }
            Operation::ChangeMode(changes) => {
                let wanted: Vec<(String, u32)> = changes.iter().map(|c| (c.path.clone(), c.from)).collect();
                match session.change_modes(&wanted) {
                    Ok(outcomes) => {
                        let mut left = Vec::new();
                        for (change, outcome) in changes.iter().zip(outcomes) {
                            if let Err(reason) = outcome {
                                errors.push(format!("Cannot restore the permissions of {}: {}", change.path, reason.trim()));
                                if reason != crate::ssh::ITEM_GONE {
                                    left.push(change.clone());
                                }
                            }
                        }
                        if !left.is_empty() {
                            remaining.push(Operation::ChangeMode(left));
                        }
                    }
                    Err(error) => {
                        errors.push(error.to_string().trim().to_string());
                        remaining.push(operation.clone());
                    }
                }
            }
            Operation::Overwrite { path, version } => {
                // The current content becomes a version too, so nothing is lost by undoing.
                if let Err(error) = session.restore_version(version, path) {
                    errors.push(error.to_string().trim().to_string());
                    remaining.push(operation.clone());
                }
            }
        }
    }
    // `remaining` was built newest first; keep the log's order.
    remaining.reverse();
    UndoResult { remaining, errors }
}

/// The confirmation text before deleting on the server.
pub fn delete_message(names: &[String], home: Option<&str>, paths: &[String]) -> String {
    let trash = home.map(|h| remote_path::join(h, crate::ssh::TRASH_FOLDER));
    let inside_trash = |p: &String| trash.as_ref().is_some_and(|t| p == t || p.starts_with(&format!("{t}/")));
    if !paths.is_empty() && paths.iter().all(inside_trash) {
        return match names {
            [one] => format!("Permanently delete {one} from the server trash? This cannot be undone."),
            _ => format!("Permanently delete {} items from the server trash? This cannot be undone.", names.len()),
        };
    }
    let what = match names {
        [one] => one.clone(),
        _ => format!("{} selected items", names.len()),
    };
    format!("Move {what} to the server trash (~/{})? You can undo this with Undo (Ctrl+Alt+Z).", crate::ssh::TRASH_FOLDER)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trash(original: &str) -> Operation {
        Operation::Trash(vec![TrashedItem { original: original.into(), trashed: format!("/t/{original}") }])
    }

    #[test]
    fn records_skips_empty_and_caps_entries() {
        let mut journal = Journal::default();
        journal.bind("site");
        journal.record("Nothing", vec![Operation::Trash(Vec::new())]);
        assert!(journal.entries().is_empty());
        for n in 0..(MAX_ENTRIES + 5) {
            journal.record(format!("Delete {n}"), vec![trash("/a")]);
        }
        assert_eq!(journal.entries().len(), MAX_ENTRIES);
        assert_eq!(journal.entries()[0].title, "Delete 5");
        journal.bind("site");
        assert_eq!(journal.entries().len(), MAX_ENTRIES);
        journal.bind("other");
        assert!(journal.entries().is_empty());
    }

    #[test]
    fn partial_undo_keeps_the_rest_and_emptying_the_trash_forgets_deletes() {
        let mut journal = Journal::default();
        journal.record("Rename", vec![Operation::Rename { from: "/a".into(), to: "/b".into() }]);
        journal.record("Plan", vec![trash("/x"), Operation::CreateFolder("/f".into())]);
        let id = journal.last().unwrap().id;
        journal.finish_undo(id, vec![trash("/x")]);
        assert_eq!(journal.last().unwrap().operations, vec![trash("/x")]);
        journal.forget_trash();
        assert_eq!(journal.entries().len(), 1);
        assert_eq!(journal.last().unwrap().title, "Rename");
        let id = journal.last().unwrap().id;
        journal.finish_undo(id, Vec::new());
        assert!(journal.last().is_none());
    }

    #[test]
    fn delete_message_says_trash_or_permanent() {
        let home = Some("/home/u");
        let names = vec!["a.txt".to_string()];
        assert!(delete_message(&names, home, &["/home/u/a.txt".into()]).starts_with("Move a.txt to the server trash"));
        assert!(delete_message(&names, home, &["/home/u/.stscp-trash/1/a.txt".into()]).starts_with("Permanently"));
        assert!(delete_message(&names, None, &["/x".into()]).contains("undo"));
    }
}
