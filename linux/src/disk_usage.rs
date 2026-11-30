// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! "What takes space on the server?" (port of `DiskUsage.swift`): one fixed, read-only script
//! (`df`, `du`, `find`) measures a folder and lists cleanup candidates (old logs, dumps,
//! caches, temporary files, very large files). The model explains the result and proposes a
//! plan from those candidates only (see `cleanup`).

use crate::ai_exclusions::AiExclusions;
use crate::cleanup::{self, human, Candidate, Category};
use crate::remote_path;

/// Folders shown to the model at most.
const FOLDER_LINES: usize = 40;
/// Candidates shown to the model at most (largest first).
const CANDIDATE_LINES: usize = 200;
/// Folder names whose whole contents are a cache.
const CACHE_FOLDERS: &[&str] = &[".cache", "cache", "caches", "tmp", "temp", ".tmp", "__pycache__", ".npm", ".thumbnails"];

/// `$1` is the folder. Prints `#df` (the disk), `#du` (KB per folder, two levels deep),
/// `#junk` (files over 1 MB named like logs, dumps, caches or temporary files) and `#big`
/// (files over 100 MB), each record `<size> <mtime> <path>` relative to the folder. Stays on
/// one file system and skips Stscp's own trash.
pub const SCRIPT: &str = r#"cd -- "$1" || exit 2
if find . -maxdepth 0 -printf '' >/dev/null 2>&1; then g=1; else g=; fi
list() {
  if [ "$g" ]; then find . -xdev -name .stscp-trash -prune -o "$@" -printf '%s %T@ %P\n'
  else find . -xdev -name .stscp-trash -prune -o "$@" -exec stat -f '%z %m %N' {} +; fi 2>/dev/null | head -n 3000
}
echo '#df'; df -Pk . 2>/dev/null | tail -n 1
echo '#du'; du -kx -d 2 . 2>/dev/null
echo '#junk'; list -type f -size +1048576c \( -name '*.log' -o -name '*.log.*' -o -name '*.[0-9].gz' -o -name core \
  -o -name 'core.[0-9]*' -o -name '*.core' -o -name '*.hprof' -o -name '*.dmp' -o -name '*.tmp' -o -name '*.temp' \
  -o -name '*.bak' -o -name '*.old' -o -name '*.swp' -o -path '*/.cache/*' -o -path '*/cache/*' -o -path '*/tmp/*' \)
echo '#big'; list -type f -size +104857600c
exit 0"#;

#[derive(Clone, Debug, PartialEq)]
pub struct Filesystem {
    pub device: String,
    pub mount: String,
    pub size: u64,
    pub used: u64,
    pub available: u64,
}

/// A measured folder.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskUsage {
    pub folder: String,
    pub filesystem: Option<Filesystem>,
    /// The whole folder, in bytes.
    pub total: Option<u64>,
    /// Subfolders (two levels), largest first, absolute paths.
    pub folders: Vec<(String, u64)>,
    /// Largest first.
    pub candidates: Vec<Candidate>,
}

fn category(relative: &str) -> Category {
    let name = remote_path::name(relative);
    let inside = format!("/{relative}");
    let gz_number = name.strip_suffix(".gz").and_then(|n| n.rsplit('.').next()).is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
    if name.ends_with(".log") || name.contains(".log.") || gz_number {
        Category::Log
    } else if name == "core" || name.starts_with("core.") || [".core", ".hprof", ".dmp"].iter().any(|e| name.ends_with(e)) {
        Category::Dump
    } else if [".tmp", ".temp", ".bak", ".old", ".swp"].iter().any(|e| name.ends_with(e)) {
        Category::Temporary
    } else if ["/.cache/", "/cache/", "/tmp/"].iter().any(|p| inside.contains(p)) {
        Category::Cache
    } else {
        Category::Large
    }
}

/// Reads the script's output for `folder`.
pub fn parse(output: &str, folder: &str) -> DiskUsage {
    let parts = cleanup::sections(output);
    let lines = |name: &str| parts.get(name).cloned().unwrap_or_default();
    let filesystem = lines("df").first().and_then(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let number = |i: usize| words.get(i).and_then(|w| w.parse::<u64>().ok()).map(|kb| kb * 1024);
        Some(Filesystem {
            device: words.first()?.to_string(),
            mount: words.get(5..).map(|w| w.join(" ")).filter(|m| !m.is_empty())?,
            size: number(1)?,
            used: number(2)?,
            available: number(3)?,
        })
    });
    let mut total = None;
    let mut folders = Vec::new();
    for line in lines("du") {
        let Some((kb, path)) = line.split_once('\t') else { continue };
        let Ok(kb) = kb.trim().parse::<u64>() else { continue };
        let relative = path.strip_prefix("./").unwrap_or(path);
        if relative == "." || relative.is_empty() {
            total = Some(kb * 1024);
        } else {
            folders.push((remote_path::join(folder, relative), kb * 1024));
        }
    }
    folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for section in ["junk", "big"] {
        for (size, modified, relative) in lines(section).into_iter().filter_map(cleanup::record) {
            let path = remote_path::join(folder, &relative);
            if seen.insert(path.clone()) {
                let category = category(&relative);
                candidates.push(Candidate { path, is_directory: false, size, modified, category, group: None });
            }
        }
    }
    for (path, size) in &folders {
        if CACHE_FOLDERS.contains(&remote_path::name(path).as_str()) && *size >= 1024 * 1024 {
            candidates.push(Candidate { path: path.clone(), is_directory: true, size: *size, modified: 0, category: Category::Cache, group: None });
        }
    }
    candidates.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    DiskUsage { folder: folder.to_string(), filesystem, total, folders, candidates }
}

/// What the model sees, and the candidates it may propose; items on the AI exclusion list
/// are left out (counted only). `home` is the server's home folder.
pub fn report(usage: &DiskUsage, exclusions: &AiExclusions, home: Option<&str>, utc_offset_minutes: i32) -> (String, Vec<Candidate>, usize) {
    let mut hidden = 0;
    let mut lines = vec![format!("Folder on the server: {}", usage.folder)];
    if let Some(fs) = &usage.filesystem {
        let percent = if fs.size > 0 { fs.used * 100 / fs.size } else { 0 };
        lines.push(format!(
            "Disk {} mounted on {}: {} of {} used ({percent}%), {} free.",
            fs.device, fs.mount, human(fs.used), human(fs.size), human(fs.available)
        ));
    }
    if let Some(total) = usage.total {
        lines.push(format!("The folder takes {} in all.", human(total)));
    }
    lines.push("Largest subfolders (two levels deep):".into());
    let mut shown = 0;
    for (path, size) in &usage.folders {
        if exclusions.excludes(path, home) {
            hidden += 1;
            continue;
        }
        if shown == FOLDER_LINES {
            break;
        }
        let note = if remote_path::name(path) == ".stscp-trash" { " (Stscp's server trash; Empty Server Trash frees it)" } else { "" };
        lines.push(format!("  {}\t{path}{note}", human(*size)));
        shown += 1;
    }
    let visible: Vec<Candidate> = usage
        .candidates
        .iter()
        .filter(|c| {
            let excluded = exclusions.excludes(&c.path, home);
            hidden += usize::from(excluded);
            !excluded
        })
        .take(CANDIDATE_LINES)
        .cloned()
        .collect();
    if visible.is_empty() {
        lines.push("Cleanup candidates: none found.".into());
    } else {
        lines.push("Cleanup candidates (path, size, modified, kind); only these may be proposed:".into());
        lines.push(cleanup::describe_candidates(&visible, utc_offset_minutes));
    }
    if hidden > 0 {
        lines.push(format!("{hidden} items are hidden by the user's AI exclusion list and cannot be proposed."));
    }
    (lines.join("\n"), visible, hidden)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_disk_folders_and_candidates() {
        let output = "#df\n/dev/sda1 1000 600 400 60% /\n#du\n10\t./a\n2048\t./var/cache\n4096\t./var\n8192\t.\n\
                      #junk\n2000000 1700000000.1 var/log/app.log.1\n3000000 1700000000 var/cache/x.bin\n\
                      #big\n200000000 1700000000 data/dump.sql\n3000000 1700000000 var/cache/x.bin\n";
        let usage = parse(output, "/srv");
        let fs = usage.filesystem.clone().unwrap();
        assert_eq!((fs.mount.as_str(), fs.used, fs.available), ("/", 600 * 1024, 400 * 1024));
        assert_eq!(usage.total, Some(8192 * 1024));
        assert_eq!(usage.folders[0], ("/srv/var".into(), 4096 * 1024));
        let kinds: Vec<(&str, Category)> = usage.candidates.iter().map(|c| (c.path.as_str(), c.category)).collect();
        assert_eq!(
            kinds,
            [
                ("/srv/data/dump.sql", Category::Large),
                ("/srv/var/cache/x.bin", Category::Cache),
                ("/srv/var/cache", Category::Cache),
                ("/srv/var/log/app.log.1", Category::Log),
            ]
        );
        assert!(usage.candidates[2].is_directory);

        let exclusions = AiExclusions::new(&["*.sql".to_string()]);
        let (text, visible, hidden) = report(&usage, &exclusions, Some("/home/u"), 0);
        assert_eq!((visible.len(), hidden), (3, 1));
        assert!(text.contains("600.0 KB of 1000.0 KB used (60%)"));
        assert!(!text.contains("dump.sql") && text.contains("1 items are hidden"));
    }

    #[test]
    fn names_say_the_kind() {
        assert_eq!(category("log/syslog.2.gz"), Category::Log);
        assert_eq!(category("core.1234"), Category::Dump);
        assert_eq!(category("x/java_pid1.hprof"), Category::Dump);
        assert_eq!(category("tmp/upload"), Category::Cache);
        assert_eq!(category("notes.bak"), Category::Temporary);
        assert_eq!(category("video.mp4"), Category::Large);
    }
}
