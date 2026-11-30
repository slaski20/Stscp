// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Duplicates and junk in a server folder (port of `Duplicates.swift`): fixed, read-only
//! commands list the files, empty folders and temporary files; files of equal size are then
//! hashed with SHA-256 on the server, and equal hashes form groups. The model only arranges
//! the plan from these lists (see `cleanup`); one copy of each group always stays.

use std::collections::HashMap;

use crate::ai_exclusions::AiExclusions;
use crate::cleanup::{self, human, Candidate, Category};
use crate::remote_path;

/// Smaller files are not compared (many tiny files are identical by nature).
pub const MIN_SIZE: u64 = 1024;
/// Files listed at most.
pub const FILE_LIMIT: usize = 20_000;
/// Files hashed at most.
pub const HASH_LIMIT: usize = 5_000;
/// Candidates shown to the model at most.
const CANDIDATE_LINES: usize = 1_000;

/// `$1` is the folder. Prints `#files` (files over 1 KB), `#empty` (empty folders) and
/// `#temp` (temporary and editor backup files), records `<size> <mtime> <path>` relative to
/// the folder. Version-control folders and Stscp's trash are skipped.
pub const SCAN_SCRIPT: &str = r#"cd -- "$1" || exit 2
if find . -maxdepth 0 -printf '' >/dev/null 2>&1; then g=1; else g=; fi
list() {
  if [ "$g" ]; then find . -xdev \( -name .git -o -name .svn -o -name .hg -o -name .stscp-trash \) -prune -o "$@" -printf '%s %T@ %P\n'
  else find . -xdev \( -name .git -o -name .svn -o -name .hg -o -name .stscp-trash \) -prune -o "$@" -exec stat -f '%z %m %N' {} +; fi 2>/dev/null
}
echo '#files'; list -type f -size +1023c | head -n 20001
echo '#empty'; list -type d -empty | head -n 2000
echo '#temp'; list -type f \( -name '*~' -o -name '*.tmp' -o -name '*.temp' -o -name '*.swp' -o -name '*.swo' \
  -o -name .DS_Store -o -name Thumbs.db -o -name '*.orig' -o -name '*.rej' -o -name '.#*' -o -name '#*#' \) | head -n 2000
exit 0"#;

/// `$1` is the folder, the rest are paths relative to it. Prints one SHA-256 (or `-`) per path.
pub const HASH_SCRIPT: &str = r#"cd -- "$1" || exit 2; shift
if command -v sha256sum >/dev/null 2>&1; then h=sha256sum
elif command -v shasum >/dev/null 2>&1; then h='shasum -a 256'
elif command -v sha256 >/dev/null 2>&1; then h='sha256 -q'
else echo 'The server has no sha256sum, shasum or sha256.' >&2; exit 3; fi
for f do
  if r=$($h "./$f" 2>/dev/null) && [ -n "$r" ]; then r=${r#\\}; printf '%.64s\n' "$r"; else echo -; fi
done"#;

#[derive(Clone, Debug, PartialEq)]
pub struct FileRecord {
    /// Relative to the scanned folder.
    pub path: String,
    pub size: u64,
    pub modified: i64,
}

/// The listing before hashing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub files: Vec<FileRecord>,
    pub empty_folders: Vec<FileRecord>,
    pub temporary: Vec<FileRecord>,
    /// More than `FILE_LIMIT` files: only part was compared.
    pub truncated: bool,
}

pub fn parse_listing(output: &str) -> Listing {
    let parts = cleanup::sections(output);
    let read = |name: &str| -> Vec<FileRecord> {
        parts
            .get(name)
            .map(|lines| {
                lines.iter().filter_map(|l| cleanup::record(l)).map(|(size, modified, path)| FileRecord { path, size, modified }).collect()
            })
            .unwrap_or_default()
    };
    let mut files = read("files");
    let truncated = files.len() > FILE_LIMIT;
    files.truncate(FILE_LIMIT);
    Listing { files, empty_folders: read("empty"), temporary: read("temp"), truncated }
}

/// Files that share their size with another one (only those can be identical), largest first,
/// at most `HASH_LIMIT`.
pub fn to_hash(listing: &Listing) -> Vec<FileRecord> {
    let mut by_size: HashMap<u64, Vec<&FileRecord>> = HashMap::new();
    for file in listing.files.iter().filter(|f| f.size >= MIN_SIZE) {
        by_size.entry(file.size).or_default().push(file);
    }
    let mut result: Vec<FileRecord> =
        by_size.into_values().filter(|g| g.len() > 1).flatten().cloned().collect();
    result.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    // Cut at a size boundary, so no group is half hashed.
    if result.len() > HASH_LIMIT {
        let cut = result[HASH_LIMIT].size;
        result.retain(|f| f.size > cut);
    }
    result
}

/// One line per path; `-` or anything that is not a hash means unknown.
pub fn parse_hashes(output: &str) -> Vec<Option<String>> {
    output
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| (l.len() == 64 && l.chars().all(|c| c.is_ascii_hexdigit())).then(|| l.to_ascii_lowercase()))
        .collect()
}

/// The finished scan.
#[derive(Clone, Debug, PartialEq)]
pub struct Scan {
    pub folder: String,
    /// Identical files (absolute paths), the group with the most wasted space first; oldest first inside.
    pub groups: Vec<Vec<FileRecord>>,
    pub empty_folders: Vec<FileRecord>,
    pub temporary: Vec<FileRecord>,
    pub truncated: bool,
    /// Files hashed.
    pub compared: usize,
}

impl Scan {
    /// Space taken by the extra copies.
    pub fn wasted(&self) -> u64 {
        self.groups.iter().map(|g| g[0].size * (g.len() as u64 - 1)).sum()
    }
}

/// Groups hashed files; `hashes` answers `hashed` in order.
pub fn build(folder: &str, listing: Listing, hashed: &[FileRecord], hashes: &[Option<String>]) -> Scan {
    let absolute = |f: &FileRecord| FileRecord { path: remote_path::join(folder, &f.path), ..f.clone() };
    let mut by_hash: HashMap<(u64, &str), Vec<FileRecord>> = HashMap::new();
    for (file, hash) in hashed.iter().zip(hashes) {
        if let Some(hash) = hash {
            by_hash.entry((file.size, hash.as_str())).or_default().push(absolute(file));
        }
    }
    let mut groups: Vec<Vec<FileRecord>> = by_hash.into_values().filter(|g| g.len() > 1).collect();
    for group in &mut groups {
        group.sort_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.path.cmp(&b.path)));
    }
    groups.sort_by(|a, b| (b[0].size * (b.len() as u64 - 1)).cmp(&(a[0].size * (a.len() as u64 - 1))).then_with(|| a[0].path.cmp(&b[0].path)));
    Scan {
        folder: folder.to_string(),
        groups,
        empty_folders: listing.empty_folders.iter().map(absolute).collect(),
        temporary: listing.temporary.iter().map(absolute).collect(),
        truncated: listing.truncated,
        compared: hashes.iter().filter(|h| h.is_some()).count(),
    }
}

/// What the model sees, and the candidates it may propose; items on the AI exclusion list
/// are left out. A group with fewer than two visible copies is left out entirely.
pub fn report(scan: &Scan, exclusions: &AiExclusions, home: Option<&str>, utc_offset_minutes: i32) -> (String, Vec<Candidate>, usize) {
    let mut hidden = 0;
    let mut visible = |path: &str| {
        let excluded = exclusions.excludes(path, home);
        hidden += usize::from(excluded);
        !excluded
    };
    let mut candidates = Vec::new();
    let mut group_index = 0;
    for group in &scan.groups {
        let shown: Vec<&FileRecord> = group.iter().filter(|f| visible(&f.path)).collect();
        if shown.len() < 2 || candidates.len() + shown.len() > CANDIDATE_LINES {
            continue;
        }
        for file in shown {
            candidates.push(Candidate {
                path: file.path.clone(),
                is_directory: false,
                size: file.size,
                modified: file.modified,
                category: Category::Duplicate,
                group: Some(group_index),
            });
        }
        group_index += 1;
    }
    for (list, category, is_directory) in
        [(&scan.empty_folders, Category::EmptyFolder, true), (&scan.temporary, Category::Temporary, false)]
    {
        for item in list.iter().filter(|f| visible(&f.path)).take(CANDIDATE_LINES / 4) {
            let size = if is_directory { 0 } else { item.size };
            candidates.push(Candidate { path: item.path.clone(), is_directory, size, modified: item.modified, category, group: None });
        }
    }
    let mut lines = vec![
        format!("Folder on the server: {}", scan.folder),
        format!(
            "{} groups of identical files ({} wasted by the extra copies), {} empty folders, {} temporary files.",
            scan.groups.len(),
            human(scan.wasted()),
            scan.empty_folders.len(),
            scan.temporary.len()
        ),
    ];
    if scan.truncated {
        lines.push(format!("The folder has more than {FILE_LIMIT} files; only the first {FILE_LIMIT} were compared."));
    }
    if candidates.is_empty() {
        lines.push("Candidates: none.".into());
    } else {
        lines.push("Candidates (path, size, modified, kind, group of identical files):".into());
        lines.push(cleanup::describe_candidates(&candidates, utc_offset_minutes));
    }
    if hidden > 0 {
        lines.push(format!("{hidden} items are hidden by the user's AI exclusion list and cannot be proposed."));
    }
    (lines.join("\n"), candidates, hidden)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, modified: i64) -> FileRecord {
        FileRecord { path: path.into(), size, modified }
    }

    #[test]
    fn hashes_equal_sizes_and_groups_equal_hashes() {
        let listing = parse_listing(
            "#files\n5000 100 a/x.iso\n5000 50 b/x.iso\n5000 70 c/other\n2048 1 solo\n#empty\n0 5 old/empty\n#temp\n1 9 a/.x.swp\n",
        );
        let hashed = to_hash(&listing);
        assert_eq!(hashed.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a/x.iso", "b/x.iso", "c/other"]);
        let same = "a".repeat(64);
        let hashes = parse_hashes(&format!("{same}\n{}\n-\n", same.to_uppercase()));
        assert_eq!(hashes.len(), 3);
        let scan = build("/srv", listing, &hashed, &hashes);
        assert_eq!(scan.groups.len(), 1);
        assert_eq!(scan.groups[0].iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["/srv/b/x.iso", "/srv/a/x.iso"]);
        assert_eq!((scan.wasted(), scan.compared), (5000, 2));
        assert_eq!(scan.empty_folders[0].path, "/srv/old/empty");

        let (text, candidates, hidden) = report(&scan, &AiExclusions::new(&[]), None, 0);
        assert_eq!(hidden, 0);
        assert_eq!(candidates.len(), 4);
        assert_eq!(candidates[0].group, Some(0));
        assert_eq!(candidates[2].category, Category::EmptyFolder);
        assert!(text.contains("1 groups of identical files (4.9 KB wasted"));

        // With one copy excluded, the group is not offered at all.
        let (_, candidates, hidden) = report(&scan, &AiExclusions::new(&["/srv/a".to_string()]), None, 0);
        assert_eq!((candidates.len(), hidden), (1, 2));
    }

    #[test]
    fn hash_limit_never_splits_a_size() {
        let mut listing = Listing::default();
        for i in 0..(HASH_LIMIT + 2) {
            listing.files.push(file(&format!("f{i}"), if i < HASH_LIMIT - 1 { 9000 } else { 2000 }, 0));
        }
        let hashed = to_hash(&listing);
        assert_eq!(hashed.len(), HASH_LIMIT - 1);
    }
}
