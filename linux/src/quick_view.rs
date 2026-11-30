// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! What the quick view panel shows for a file (port of `QuickView.swift`): text and logs as
//! read-only text (logs from their end), images as pictures; nothing leaves this computer
//! except the bounded read from the server. No model is involved.

/// How much text is read for the panel.
pub const TEXT_LIMIT: usize = 256 * 1024;
/// Larger images are not downloaded for the panel.
pub const IMAGE_LIMIT: u64 = 20 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image,
}

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", "svg"];

fn extension(name: &str) -> String {
    match name.rfind('.') {
        Some(index) if index > 0 => name[index + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

pub fn kind(name: &str) -> Kind {
    if IMAGE_EXTENSIONS.contains(&extension(name).as_str()) { Kind::Image } else { Kind::Text }
}

/// Logs are read from their end, where the newest lines are: `*.log`, rotated `x.log.1`,
/// and the usual names in `/var/log` (`syslog`, `messages`).
pub fn reads_from_end(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let base = lower.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    base.ends_with(".log") || lower.contains(".log.") || ["syslog", "messages", "kern", "auth", "dmesg"].contains(&base)
}

/// The text to show, or why there is none. `text` is what was read (up to `TEXT_LIMIT`
/// bytes), `size` the whole file; a cut-off first or last line is dropped.
pub fn text(text: &str, size: u64, from_end: bool) -> Result<String, String> {
    if text.contains('\0') {
        return Err("Binary file: no preview.".into());
    }
    let truncated = size > text.len() as u64;
    let mut shown = text;
    if truncated {
        if from_end {
            if let Some(index) = shown.find('\n') {
                shown = &shown[index + 1..];
            }
        } else if let Some(index) = shown.rfind('\n') {
            shown = &shown[..index + 1];
        }
    }
    Ok(shown.to_string())
}

/// The line under the panel's title, e.g. “last 256 KB of 3.1 MB”.
pub fn note(size: u64, shown: usize, from_end: bool, format_size: impl Fn(u64) -> String) -> String {
    if size <= shown as u64 {
        format_size(size)
    } else if from_end {
        format!("last {} of {}", format_size(shown as u64), format_size(size))
    } else {
        format!("first {} of {}", format_size(shown as u64), format_size(size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_log_names() {
        assert_eq!(kind("Photo.JPG"), Kind::Image);
        assert_eq!(kind("notes.txt"), Kind::Text);
        assert_eq!(kind(".png"), Kind::Text);
        for name in ["app.log", "app.log.1", "syslog", "syslog.2", "access.log.2.gz", "messages"] {
            assert!(reads_from_end(name), "{name}");
        }
        for name in ["catalog", "blog.txt", "notes.md"] {
            assert!(!reads_from_end(name), "{name}");
        }
    }

    #[test]
    fn text_drops_cut_lines_and_refuses_binaries() {
        assert_eq!(text("a\nb\nc", 5, true).unwrap(), "a\nb\nc");
        assert_eq!(text("tial\nnew\n", 100, true).unwrap(), "new\n");
        assert_eq!(text("first\nsec", 100, false).unwrap(), "first\n");
        assert!(text("PNG\0\0", 5, false).is_err());
        let format = |n: u64| format!("{n} B");
        assert_eq!(note(10, 10, false, format), "10 B");
        assert_eq!(note(100, 10, true, format), "last 10 B of 100 B");
    }
}
