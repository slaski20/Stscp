// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! File versions on the server (port of `FileVersions.swift`). Before stscp replaces a file on
//! the server (upload, edit with upload on save, restore), the old content is copied to
//! `~/.stscp-trash/versions/<full path>/<stamp>`, so an overwrite can be undone and older
//! versions compared and restored. The newest `KEPT` versions of each file stay.
//!
//! Also the line diff used to compare a version with the current file.

use crate::remote_path;

/// How many versions of one file are kept; older ones are removed when a new one is saved.
pub const KEPT: usize = 20;

/// Shared by the scripts: `save <path> <name>` copies a regular file into its versions folder
/// (owner-only) and prints where; nothing when there is no such file. `prune <path> <count>`
/// removes all but the newest versions. Paths travel as positional arguments.
const PRELUDE: &str = r#"h=${HOME%/}; case $h in /?*) ;; *) echo 'The remote home folder is unknown.' >&2; exit 3;; esac
vdir() { case $1 in /*) printf '%s' "$h/.stscp-trash/versions$1";; *) printf '%s' "$h/.stscp-trash/versions/$1";; esac; }
save() (
  [ -f "$1" ] || exit 0
  umask 077; d=$(vdir "$1")
  mkdir -p -- "$d" && cp -p -- "$1" "$d/$2" || exit 1
  printf '%s\n' "$d/$2"
)
prune() {
  d=$(vdir "$1"); [ -d "$d" ] || return 0
  ls -1 -- "$d" | sort -r | tail -n "+$(($2+1))" | while IFS= read -r v; do rm -f -- "$d/$v"; done
}
"#;

/// `$1` path, `$2` version name, `$3` how many to keep. Prints the saved version, or nothing
/// when the file did not exist (a new upload).
pub fn save_script() -> String {
    format!(
        "{PRELUDE}s=$(save \"$1\" \"$2\") || {{ printf 'Cannot keep the previous version of %s.\\n' \"$1\" >&2; exit 1; }}\n\
         prune \"$1\" \"$3\"; printf '%s\\n' \"$s\""
    )
}

/// `$1` the file. Prints `<size> <version path>` per version.
pub fn list_script() -> String {
    format!(
        "{PRELUDE}d=$(vdir \"$1\"); [ -d \"$d\" ] || exit 0\n\
         for v in \"$d\"/*; do [ -f \"$v\" ] || continue; printf '%s %s\\n' \"$(wc -c < \"$v\" | tr -d ' ')\" \"$v\"; done"
    )
}

/// `$1` version, `$2` file, `$3` name for saving the current content, `$4` how many to keep.
/// Saves the current content as a version first, so a restore can itself be undone, then copies
/// the version over the file (the file keeps its owner and permissions). Prints the saved version.
pub fn restore_script() -> String {
    format!(
        "{PRELUDE}[ -f \"$1\" ] || {{ echo 'This version is no longer on the server (the server trash was emptied).' >&2; exit 2; }}\n\
         if [ -d \"$2\" ]; then printf '%s is a folder now.\\n' \"$2\" >&2; exit 2; fi\n\
         s=$(save \"$2\" \"$3\") || {{ printf 'Cannot keep the current version of %s.\\n' \"$2\" >&2; exit 1; }}\n\
         cp -- \"$1\" \"$2\" || exit 1\n\
         prune \"$2\" \"$4\"; printf '%s\\n' \"$s\""
    )
}

/// One saved version of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// Where the version lives in the server trash.
    pub path: String,
    pub size: u64,
    /// When it was saved, e.g. “2026-12-04 14:05:09”, read from the name.
    pub saved: String,
}

/// Reads `list_script` output, newest first.
pub fn parse_list(output: &str) -> Vec<Version> {
    let mut versions: Vec<Version> = output
        .lines()
        .filter_map(|line| {
            let (size, path) = line.split_once(' ')?;
            Some(Version { path: path.to_string(), size: size.trim().parse().ok()?, saved: saved_time(&remote_path::name(path)) })
        })
        .collect();
    versions.sort_by_key(|v| std::cmp::Reverse(remote_path::name(&v.path)));
    versions
}

/// `20261204-140509-ab12cd34` → `2026-12-04 14:05:09`; other names stay as they are.
pub fn saved_time(name: &str) -> String {
    let b = name.as_bytes();
    if b.len() >= 15 && b[8] == b'-' && b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit) {
        format!("{}-{}-{} {}:{}:{}", &name[0..4], &name[4..6], &name[6..8], &name[9..11], &name[11..13], &name[13..15])
    } else {
        name.to_string()
    }
}

/// Reads the single line `save_script`/`restore_script` print: the saved version, if any.
pub fn parse_saved(output: &str) -> Option<String> {
    output.lines().map(str::trim).find(|l| l.starts_with('/')).map(str::to_string)
}

// MARK: - Diff

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Same(String),
    Removed(String),
    Added(String),
    /// Unchanged lines left out between changes.
    Skipped(usize),
}

/// Most lines on one side that are compared; larger files are only summarized.
pub const MAX_DIFF_LINES: usize = 6000;

/// A line diff (longest common subsequence) with `context` unchanged lines around each change;
/// `None` when a side has more than `MAX_DIFF_LINES` lines.
pub fn diff(old: &str, new: &str, context: usize) -> Option<Vec<DiffLine>> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() > MAX_DIFF_LINES || b.len() > MAX_DIFF_LINES {
        return None;
    }
    // Common prefix and suffix first: usually most of a file, and they keep the table small.
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let (n, m) = (ma.len(), mb.len());
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if ma[i] == mb[j] {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    let mut full: Vec<DiffLine> = a[..prefix].iter().map(|l| DiffLine::Same(l.to_string())).collect();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && ma[i] == mb[j] {
            full.push(DiffLine::Same(ma[i].to_string()));
            i += 1;
            j += 1;
        } else if i < n && (j == m || table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1]) {
            full.push(DiffLine::Removed(ma[i].to_string()));
            i += 1;
        } else {
            full.push(DiffLine::Added(mb[j].to_string()));
            j += 1;
        }
    }
    full.extend(a[a.len() - suffix..].iter().map(|l| DiffLine::Same(l.to_string())));
    Some(with_context(full, context))
}

/// Keeps `context` unchanged lines around changes and folds the rest into `Skipped`.
fn with_context(lines: Vec<DiffLine>, context: usize) -> Vec<DiffLine> {
    let changed: Vec<usize> =
        lines.iter().enumerate().filter(|(_, l)| !matches!(l, DiffLine::Same(_))).map(|(i, _)| i).collect();
    let keep = |index: usize| changed.iter().any(|&c| index + context >= c && index <= c + context);
    let mut out = Vec::new();
    let mut skipped = 0;
    for (index, line) in lines.into_iter().enumerate() {
        if matches!(line, DiffLine::Same(_)) && !keep(index) {
            skipped += 1;
            continue;
        }
        if skipped > 0 {
            out.push(DiffLine::Skipped(skipped));
            skipped = 0;
        }
        out.push(line);
    }
    if skipped > 0 {
        out.push(DiffLine::Skipped(skipped));
    }
    out
}

/// Lines added and removed, e.g. for “+3 −1”.
pub fn stats(lines: &[DiffLine]) -> (usize, usize) {
    let added = lines.iter().filter(|l| matches!(l, DiffLine::Added(_))).count();
    let removed = lines.iter().filter(|l| matches!(l, DiffLine::Removed(_))).count();
    (added, removed)
}

/// Text that is not shown as a diff: NUL bytes mean a binary file.
pub fn is_binary(text: &str) -> bool {
    text.contains('\0')
}

/// The diff as plain text with `+`/`-` markers, for the versions window.
#[cfg(test)]
pub fn render(lines: &[DiffLine]) -> String {
    if lines.iter().all(|l| matches!(l, DiffLine::Same(_) | DiffLine::Skipped(_))) {
        return "No differences.".into();
    }
    lines
        .iter()
        .map(|line| match line {
            DiffLine::Same(text) => format!("  {text}"),
            DiffLine::Removed(text) => format!("- {text}"),
            DiffLine::Added(text) => format!("+ {text}"),
            DiffLine::Skipped(count) => format!("  ⋯ {count} unchanged line{}", if *count == 1 { "" } else { "s" }),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_marks_changes_with_context() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh";
        let new = "a\nb\nc\nD\ne\nf\ng\nh\ni";
        let lines = diff(old, new, 1).unwrap();
        assert_eq!(
            lines,
            vec![
                DiffLine::Skipped(2),
                DiffLine::Same("c".into()),
                DiffLine::Removed("d".into()),
                DiffLine::Added("D".into()),
                DiffLine::Same("e".into()),
                DiffLine::Skipped(2),
                DiffLine::Same("h".into()),
                DiffLine::Added("i".into()),
            ]
        );
        assert_eq!(stats(&lines), (2, 1));
        assert!(render(&lines).contains("+ D"));
        assert_eq!(render(&diff("x", "x", 3).unwrap()), "No differences.");
    }

    #[test]
    fn diff_handles_insertions_deletions_and_size_limit() {
        let lines = diff("one\ntwo\nthree", "zero\none\nthree", 0).unwrap();
        assert_eq!(stats(&lines), (1, 1));
        assert!(lines.contains(&DiffLine::Removed("two".into())));
        assert!(lines.contains(&DiffLine::Added("zero".into())));
        let big = "x\n".repeat(MAX_DIFF_LINES + 1);
        assert!(diff(&big, "x", 3).is_none());
        assert!(is_binary("a\0b"));
    }

    #[test]
    fn parses_versions_newest_first() {
        let output = "12 /h/.stscp-trash/versions/etc/a.conf/20261201-090000-aaaa\n\
                      30 /h/.stscp-trash/versions/etc/a.conf/20261204-140509-bbbb\n";
        let versions = parse_list(output);
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].size, 30);
        assert_eq!(versions[0].saved, "2026-12-04 14:05:09");
        assert_eq!(saved_time("other"), "other");
        assert_eq!(parse_saved("\n/h/v/1\n"), Some("/h/v/1".into()));
        assert_eq!(parse_saved("\n"), None);
    }
}
