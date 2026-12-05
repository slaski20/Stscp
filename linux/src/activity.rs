// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Activity Summary (port of `ActivitySummary.swift`): what happened in this window (finished
//! transfers and server changes from the operation log), with built-in tips that cost nothing
//! and send nothing anywhere, and an optional question to the configured model for a summary and
//! suggestions. Opened only from a button or the menu, never by itself.
//!
//! Paths shown here may go to a model, so excluded ones (Settings > Never send to the AI) are
//! replaced before anything is built; error texts and log titles are redacted.

use std::collections::HashMap;

use crate::ai_exclusions::{AiExclusions, PLACEHOLDER};
use crate::error_help;
use crate::journal::{JournalEntry, Operation};
use crate::llm::Model;
use crate::remote_path;
use crate::ssh::Direction;

/// One finished transfer, kept by the transfer queue (in memory only).
#[derive(Clone, Debug, PartialEq)]
pub struct TransferRecord {
    pub direction: Direction,
    pub local: String,
    pub remote: String,
    pub is_directory: bool,
    /// Size of a single file when known; folders have none.
    pub bytes: Option<u64>,
    pub seconds: f64,
    pub compressed: bool,
    pub is_move: bool,
    /// The failure, or `None` when the transfer completed.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tip {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub lines: Vec<String>,
    pub tips: Vec<Tip>,
}

/// What the summary needs besides the history.
pub struct Context<'a> {
    pub parallel: u32,
    pub compress: bool,
    /// Fills in example commands of built-in error fixes.
    pub host: Option<&'a str>,
    pub exclusions: &'a AiExclusions,
    pub local_home: Option<&'a str>,
    pub remote_home: Option<&'a str>,
}

impl Context<'_> {
    fn local(&self, path: &str) -> String {
        if self.exclusions.excludes(path, self.local_home) { PLACEHOLDER.to_string() } else { path.to_string() }
    }

    fn remote(&self, path: &str) -> String {
        if self.exclusions.excludes(path, self.remote_home) { PLACEHOLDER.to_string() } else { path.to_string() }
    }

    fn redact(&self, text: &str) -> String {
        let homes: Vec<&str> = self.local_home.into_iter().chain(self.remote_home).collect();
        self.exclusions.redact(text, &homes)
    }

    /// The side the transfer read from: local for uploads, the server for downloads.
    fn source(&self, record: &TransferRecord) -> (String, String) {
        match record.direction {
            Direction::Upload => (self.local(&parent(&record.local)), self.local(&record.local)),
            Direction::Download => (self.remote(&remote_path::parent(&record.remote)), self.remote(&record.remote)),
        }
    }
}

/// Files sent one by one from the same folder before folder transfer is suggested.
pub const ONE_BY_ONE_FILES: usize = 10;
/// Uploads of the same file before Edit (F4) is suggested.
pub const REPEATED_UPLOADS: usize = 3;
/// Seconds spent on folder transfers without gzip before compression is suggested.
pub const SLOW_FOLDER_SECONDS: f64 = 30.0;
/// Folders that can be rebuilt on the other side and rarely need copying.
const JUNK: [&str; 5] = ["node_modules", ".git", "__pycache__", ".venv", ".DS_Store"];
const DROPPED: [&str; 7] = [
    "connection closed",
    "connection reset",
    "broken pipe",
    "mux_client",
    "lost connection",
    "closed by remote host",
    "kex_exchange_identification",
];

fn parent(path: &str) -> String {
    std::path::Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn name(path: &str) -> String {
    remote_path::name(path)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Decimal units, like the panels.
pub fn size_text(bytes: u64) -> String {
    let units = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < units.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} bytes") } else { format!("{value:.1} {}", units[unit]) }
}

fn duration_text(seconds: f64) -> String {
    let total = seconds.round() as u64;
    if total < 60 { format!("{total} s") } else { format!("{} min {} s", total / 60, total % 60) }
}

/// The first line of an error, shortened, so the same failure groups together.
fn error_key(error: &str) -> String {
    let line = error.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() > 160 { format!("{}…", line.chars().take(160).collect::<String>()) } else { line.to_string() }
}

/// Counts in first-seen order, so ties keep the order things happened in.
fn counted<K: std::hash::Hash + Eq + Clone>(keys: impl Iterator<Item = K>) -> Vec<(K, usize)> {
    let mut order: Vec<K> = Vec::new();
    let mut counts: HashMap<K, usize> = HashMap::new();
    for key in keys {
        let count = counts.entry(key.clone()).or_insert(0);
        if *count == 0 {
            order.push(key);
        }
        *count += 1;
    }
    let mut result: Vec<(K, usize)> = order.into_iter().map(|k| { let n = counts[&k]; (k, n) }).collect();
    result.sort_by(|a, b| b.1.cmp(&a.1));
    result
}

pub fn summarize(records: &[TransferRecord], journal: &[JournalEntry], context: &Context) -> Summary {
    let mut summary = Summary::default();
    if records.is_empty() && journal.is_empty() {
        summary.lines.push(
            "Nothing yet. Transfers and server changes made in this window appear here.".to_string(),
        );
        return summary;
    }
    summary.lines.extend(transfer_lines(records, context));
    if let Some(line) = journal_line(journal) {
        summary.lines.push(line);
    }
    summary.tips = tips(records, journal, context);
    summary
}

fn transfer_lines(records: &[TransferRecord], context: &Context) -> Vec<String> {
    if records.is_empty() {
        return vec!["No transfers yet.".to_string()];
    }
    let uploads = records.iter().filter(|r| r.direction == Direction::Upload).count();
    let downloads = records.len() - uploads;
    let folders = records.iter().filter(|r| r.is_directory).count();
    let failed = records.iter().filter(|r| r.error.is_some()).count();
    let mut first = format!("Transfers: {}, {}", plural(uploads, "upload", "uploads"), plural(downloads, "download", "downloads"));
    if folders > 0 {
        first.push_str(&format!(" ({})", plural(folders, "folder", "folders")));
    }
    first.push_str(&if failed > 0 { format!("; {failed} failed.") } else { ", all completed.".to_string() });
    let mut lines = vec![first];

    let done: Vec<&TransferRecord> = records.iter().filter(|r| r.error.is_none()).collect();
    let sent: u64 = done.iter().filter(|r| r.direction == Direction::Upload).filter_map(|r| r.bytes).sum();
    let received: u64 = done.iter().filter(|r| r.direction == Direction::Download).filter_map(|r| r.bytes).sum();
    if sent + received > 0 {
        let mut line = format!("Files of known size: {} sent, {} received", size_text(sent), size_text(received));
        let seconds: f64 = done.iter().filter(|r| r.bytes.is_some()).map(|r| r.seconds).sum();
        if seconds >= 1.0 {
            line.push_str(&format!(", about {}/s per transfer", size_text(((sent + received) as f64 / seconds) as u64)));
        }
        line.push('.');
        lines.push(line);
    }
    let folders = counted(records.iter().map(|r| context.remote(&remote_path::parent(&r.remote))));
    if let Some((folder, count)) = folders.first() {
        if *count >= 3 {
            lines.push(format!("Busiest server folder: {folder} ({count} transfers)."));
        }
    }
    lines
}

fn journal_line(journal: &[JournalEntry]) -> Option<String> {
    let (mut trashed, mut renames, mut folders, mut modes, mut replaced) = (0, 0, 0, 0, 0);
    for operation in journal.iter().flat_map(|e| &e.operations) {
        match operation {
            Operation::Trash(items) => trashed += items.len(),
            Operation::Rename { .. } => renames += 1,
            Operation::CreateFolder(_) => folders += 1,
            Operation::ChangeMode(changes) => modes += changes.len(),
            Operation::Overwrite { .. } => replaced += 1,
        }
    }
    let mut parts = Vec::new();
    if trashed > 0 {
        parts.push(format!("{} moved to the server trash", plural(trashed, "item", "items")));
    }
    if renames > 0 {
        parts.push(plural(renames, "rename", "renames"));
    }
    if folders > 0 {
        parts.push(plural(folders, "new folder", "new folders"));
    }
    if modes > 0 {
        parts.push(plural(modes, "permission change", "permission changes"));
    }
    if replaced > 0 {
        parts.push(format!("{} replaced (old versions kept)", plural(replaced, "file", "files")));
    }
    if parts.is_empty() { None } else { Some(format!("Server changes: {}.", parts.join(", "))) }
}

fn tips(records: &[TransferRecord], journal: &[JournalEntry], context: &Context) -> Vec<Tip> {
    let mut tips = Vec::new();

    // Failures, the same message once, with the built-in fix when there is one.
    let failures = counted(records.iter().filter_map(|r| r.error.as_deref()).map(error_key));
    for (message, count) in failures.iter().take(3) {
        let fix = error_help::explain(message, context.host).map(|e| e.fix).unwrap_or_else(|| {
            "Use Explain next to the failed transfer in the transfer list for a closer look.".to_string()
        });
        let title = format!("{} failed: {}", plural(*count, "transfer", "transfers"), context.redact(message));
        tips.push(Tip { title, detail: fix });
    }

    let dropped = records
        .iter()
        .filter_map(|r| r.error.as_deref())
        .any(|e| { let e = e.to_lowercase(); DROPPED.iter().any(|d| e.contains(d)) });
    if dropped && context.parallel > 2 {
        tips.push(Tip {
            title: "The server dropped connections during transfers".to_string(),
            detail: format!(
                "Lower Parallel transfers in Settings from {} to 2. All transfers share one SSH connection, and some \
                 servers (MaxSessions, fail2ban) cut it off under load.",
                context.parallel
            ),
        });
    }

    // Many single files from one folder: one scp run each.
    let singles = counted(
        records
            .iter()
            .filter(|r| !r.is_directory && r.error.is_none())
            .map(|r| (r.direction == Direction::Upload, context.source(r).0)),
    );
    for ((_, folder), count) in singles.iter().filter(|(_, n)| *n >= ONE_BY_ONE_FILES).take(2) {
        tips.push(Tip {
            title: format!("{count} files from {folder} were copied one by one"),
            detail: "Each file needs its own scp run. Copying their folder sends everything as one tar stream, which \
                     is much faster for many small files, and Compare & Sync (Ctrl+Shift+C) copies only what changed."
                .to_string(),
        });
    }

    let repeated = counted(
        records
            .iter()
            .filter(|r| r.direction == Direction::Upload && !r.is_directory && r.error.is_none())
            .map(|r| context.remote(&r.remote)),
    );
    for (path, count) in repeated.iter().filter(|(_, n)| *n >= REPEATED_UPLOADS).take(2) {
        tips.push(Tip {
            title: format!("{} was uploaded {count} times", name(path)),
            detail: "Open it with F4 (Edit) instead: stscp downloads it once and uploads it again every time you save."
                .to_string(),
        });
    }

    let folders = counted(
        records
            .iter()
            .filter(|r| r.is_directory && r.error.is_none())
            .map(|r| (r.direction == Direction::Upload, context.remote(&r.remote))),
    );
    for ((upload, path), count) in folders.iter().filter(|(_, n)| *n >= 2).take(2) {
        tips.push(Tip {
            title: format!("The folder {} was {} {count} times", name(path), if *upload { "uploaded" } else { "downloaded" }),
            detail: "Compare & Sync (Ctrl+Shift+C) copies only new and changed files instead of the whole folder."
                .to_string(),
        });
    }

    if !context.compress {
        let seconds: f64 = records.iter().filter(|r| r.is_directory && r.error.is_none()).map(|r| r.seconds).sum();
        if seconds >= SLOW_FOLDER_SECONDS {
            tips.push(Tip {
                title: format!("Folder transfers took {}", duration_text(seconds)),
                detail: "On a slow link, turn on Compress folder transfers (gzip) in Settings when the folders hold \
                         text, code or logs. It does not help with photos, videos or archives."
                    .to_string(),
            });
        }
    }

    let junk: Vec<&str> = JUNK
        .iter()
        .copied()
        .filter(|j| records.iter().any(|r| r.local.split('/').chain(r.remote.split('/')).any(|part| part == *j)))
        .collect();
    if !junk.is_empty() {
        tips.push(Tip {
            title: format!("Transfers included {}", junk.join(", ")),
            detail: "These can usually be rebuilt on the other side. Leave them out with Compare & Sync's exclusions, \
                     or ask the command bar (Ctrl+K), e.g. \"upload app without node_modules and .git\"."
                .to_string(),
        });
    }

    let in_trash: usize = journal
        .iter()
        .flat_map(|e| &e.operations)
        .map(|o| if let Operation::Trash(items) = o { items.len() } else { 0 })
        .sum();
    if in_trash > 0 {
        tips.push(Tip {
            title: format!("{} still in the server trash", plural(in_trash, "deleted item is", "deleted items are")),
            detail: format!(
                "They still take space in ~/{}. Once you are sure, Empty Server Trash in the Operation Log frees it \
                 (Undo is then no longer possible).",
                crate::ssh::TRASH_FOLDER
            ),
        });
    }
    tips
}

const SYSTEM_PROMPT: &str = "You review recent activity in stscp, a two-pane file transfer app (local computer on the left, \
an SSH server on the right). Features you may recommend:
- F5/F6 copy/move the selection; a folder goes as one tar stream over ssh, single files each with their own scp run.
- Settings: Parallel transfers (1-4, all sharing one SSH connection); Compress folder transfers (gzip).
- Compare & Sync (Ctrl+Shift+C): compares two folders and copies only new and changed files, with exclusions.
- F4 Edit: downloads a server file once and uploads it on every save.
- Command bar (Ctrl+K): a task in the user's own words becomes a plan that runs after approval.
- Smart search (Ctrl+Shift+F), Quick View (Ctrl+Y), batch rename (Shift+F2).
- Deletes go to the server trash with Undo; the Operation Log can empty it.
- Assistant menu: What Takes Space on the Server?, Duplicates and Junk, What Happened Then? (logs).

Write a short summary of what the user did (2-4 sentences), then at most 4 numbered suggestions that would save time, \
bandwidth or disk space, each based on the data given and naming the stscp feature or setting to use. Do not repeat the \
built-in tips word for word; add to them or say which matters most. Never invent numbers or files. If everything looks \
efficient, say so. Plain text, no headings, no preamble, at most 220 words.";

/// Most recent transfers sent to the model.
pub const PROMPT_TRANSFERS: usize = 40;

/// The question sent with `SYSTEM_PROMPT`; paths and messages are already filtered.
pub fn prompt(
    summary: &Summary,
    records: &[TransferRecord],
    journal: &[JournalEntry],
    context: &Context,
    language: &str,
) -> String {
    let mut text = format!(
        "Settings: parallel transfers {}, gzip for folders {}.\nThis computer: Linux (Ubuntu/GTK build of stscp).\n\nSummary:\n",
        context.parallel,
        if context.compress { "on" } else { "off" }
    );
    for line in &summary.lines {
        text.push_str(&format!("- {line}\n"));
    }
    if !summary.tips.is_empty() {
        text.push_str("\nBuilt-in tips already shown to the user:\n");
        for tip in &summary.tips {
            text.push_str(&format!("- {}\n", tip.title));
        }
    }
    let skip = records.len().saturating_sub(PROMPT_TRANSFERS);
    if !records.is_empty() {
        text.push_str(&format!("\nTransfers (oldest first, last {}):\n", records.len() - skip));
    }
    for record in &records[skip..] {
        let kind = if record.is_directory { "folder" } else { "file" };
        let verb = match (record.direction, record.is_move) {
            (Direction::Upload, false) => "upload",
            (Direction::Upload, true) => "move up",
            (Direction::Download, false) => "download",
            (Direction::Download, true) => "move down",
        };
        let size = record.bytes.map(|b| format!(" {}", size_text(b))).unwrap_or_default();
        let gzip = if record.compressed && record.is_directory { ", gzip" } else { "" };
        let outcome = match &record.error {
            None => "ok".to_string(),
            Some(error) => format!("failed: {}", context.redact(&error_key(error))),
        };
        let (from, to) = match record.direction {
            Direction::Upload => (context.local(&record.local), context.remote(&record.remote)),
            Direction::Download => (context.remote(&record.remote), context.local(&record.local)),
        };
        text.push_str(&format!(
            "- {verb} {kind}{size} in {:.1} s{gzip}, {outcome}: {from} -> {to}\n",
            record.seconds
        ));
    }
    if !journal.is_empty() {
        text.push_str("\nServer changes (oldest first):\n");
        for entry in journal {
            text.push_str(&format!("- {} {}\n", entry.time, context.redact(&entry.title)));
        }
    }
    text.push_str(&format!("\nReply in the user's language (locale {language})."));
    text
}

/// Blocks; run it through `background::blocking`.
pub fn ask(model: &dyn Model, prompt: &str) -> Result<String, String> {
    let text = model.complete(SYSTEM_PROMPT, prompt)?;
    if text.trim().is_empty() {
        return Err(format!("{} returned no summary.", model.name()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(direction: Direction, local: &str, remote: &str) -> TransferRecord {
        TransferRecord {
            direction,
            local: local.into(),
            remote: remote.into(),
            is_directory: false,
            bytes: Some(1000),
            seconds: 0.5,
            compressed: false,
            is_move: false,
            error: None,
        }
    }

    fn context(exclusions: &AiExclusions) -> Context<'_> {
        Context {
            parallel: 3,
            compress: false,
            host: Some("example.org"),
            exclusions,
            local_home: Some("/home/me"),
            remote_home: Some("/home/deploy"),
        }
    }

    fn titles(summary: &Summary) -> Vec<String> {
        summary.tips.iter().map(|t| t.title.clone()).collect()
    }

    #[test]
    fn empty_history_says_so_without_tips() {
        let exclusions = AiExclusions::new(&[]);
        let summary = summarize(&[], &[], &context(&exclusions));
        assert!(summary.lines[0].starts_with("Nothing yet"));
        assert!(summary.tips.is_empty());
    }

    #[test]
    fn counts_transfers_and_bytes() {
        let exclusions = AiExclusions::new(&[]);
        let mut failed = record(Direction::Download, "/home/me/b", "/srv/b");
        failed.error = Some("scp: /srv/b: No such file or directory".into());
        let records = vec![record(Direction::Upload, "/home/me/a", "/srv/a"), failed];
        let summary = summarize(&records, &[], &context(&exclusions));
        assert_eq!(summary.lines[0], "Transfers: 1 upload, 1 download; 1 failed.");
        assert!(summary.lines[1].starts_with("Files of known size: 1.0 KB sent, 0 bytes received"));
        assert!(titles(&summary)[0].starts_with("1 transfer failed: scp: /srv/b: No such file"));
        assert!(summary.tips[0].detail.contains("Refresh the panel"));
    }

    #[test]
    fn suggests_folder_transfer_for_files_sent_one_by_one() {
        let exclusions = AiExclusions::new(&[]);
        let records: Vec<_> = (0..ONE_BY_ONE_FILES)
            .map(|i| record(Direction::Upload, &format!("/home/me/site/{i}.html"), &format!("/srv/www/{i}.html")))
            .collect();
        let summary = summarize(&records, &[], &context(&exclusions));
        assert!(titles(&summary).contains(&"10 files from /home/me/site were copied one by one".to_string()));
        assert!(summary.lines.contains(&"Busiest server folder: /srv/www (10 transfers).".to_string()));
    }

    #[test]
    fn suggests_edit_for_repeated_uploads_and_sync_for_repeated_folders() {
        let exclusions = AiExclusions::new(&[]);
        let mut records = vec![record(Direction::Upload, "/home/me/app.conf", "/etc/app.conf"); REPEATED_UPLOADS];
        let mut folder = record(Direction::Upload, "/home/me/site", "/srv/site");
        folder.is_directory = true;
        folder.bytes = None;
        folder.seconds = 20.0;
        records.extend([folder.clone(), folder]);
        let summary = summarize(&records, &[], &context(&exclusions));
        let titles = titles(&summary);
        assert!(titles.contains(&"app.conf was uploaded 3 times".to_string()));
        assert!(titles.contains(&"The folder site was uploaded 2 times".to_string()));
        assert!(titles.contains(&"Folder transfers took 40 s".to_string()));
    }

    #[test]
    fn dropped_connections_suggest_fewer_parallel_transfers_only_above_two() {
        let exclusions = AiExclusions::new(&[]);
        let mut failed = record(Direction::Upload, "/home/me/a", "/srv/a");
        failed.error = Some("Connection closed by remote host".into());
        let mut ctx = context(&exclusions);
        let summary = summarize(&[failed.clone()], &[], &ctx);
        assert!(titles(&summary).iter().any(|t| t.contains("dropped connections")));
        ctx.parallel = 2;
        let summary = summarize(&[failed], &[], &ctx);
        assert!(!titles(&summary).iter().any(|t| t.contains("dropped connections")));
    }

    #[test]
    fn junk_and_server_trash_get_tips() {
        let exclusions = AiExclusions::new(&[]);
        let records = vec![record(Direction::Upload, "/home/me/app/node_modules", "/srv/app/node_modules")];
        let journal = vec![JournalEntry {
            id: 1,
            title: "Delete 2 items".into(),
            time: "14:05".into(),
            operations: vec![Operation::Trash(vec![
                crate::journal::TrashedItem { original: "/srv/x".into(), trashed: "/t/1".into() },
                crate::journal::TrashedItem { original: "/srv/y".into(), trashed: "/t/2".into() },
            ])],
        }];
        let summary = summarize(&records, &journal, &context(&exclusions));
        assert!(summary.lines.contains(&"Server changes: 2 items moved to the server trash.".to_string()));
        let titles = titles(&summary);
        assert!(titles.contains(&"Transfers included node_modules".to_string()));
        assert!(titles.contains(&"2 deleted items are still in the server trash".to_string()));
    }

    #[test]
    fn excluded_paths_never_reach_the_summary_or_prompt() {
        let exclusions = AiExclusions::new(&["~/secret".to_string(), "*.pem".to_string()]);
        let ctx = context(&exclusions);
        let mut records: Vec<_> = (0..ONE_BY_ONE_FILES)
            .map(|i| record(Direction::Upload, &format!("/home/me/secret/{i}.txt"), &format!("/srv/in/{i}.txt")))
            .collect();
        let mut failed = record(Direction::Download, "/home/me/k.pem", "/home/deploy/k.pem");
        failed.error = Some("scp: /home/deploy/k.pem: Permission denied".into());
        records.push(failed);
        let summary = summarize(&records, &[], &ctx);
        let prompt = prompt(&summary, &records, &[], &ctx, "pl_PL");
        let shown = format!("{summary:?}");
        for text in [&shown, &prompt] {
            assert!(!text.contains("/home/me/secret"), "{text}");
            assert!(!text.contains("k.pem"), "{text}");
        }
        assert!(prompt.contains(PLACEHOLDER));
        assert!(prompt.contains("locale pl_PL"));
    }

    #[test]
    fn prompt_lists_only_the_most_recent_transfers() {
        let exclusions = AiExclusions::new(&[]);
        let ctx = context(&exclusions);
        let records: Vec<_> = (0..PROMPT_TRANSFERS + 5)
            .map(|i| record(Direction::Download, &format!("/home/me/{i}"), &format!("/srv/f{i}")))
            .collect();
        let summary = summarize(&records, &[], &ctx);
        let prompt = prompt(&summary, &records, &[], &ctx, "en_US");
        assert!(!prompt.contains("/srv/f4 "));
        assert!(prompt.contains("/srv/f5 -> /home/me/5"));
        assert!(prompt.contains(&format!("last {PROMPT_TRANSFERS}")));
    }
}
