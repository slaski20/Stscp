// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The AI exclusion list from Settings (port of `AIExclusions.swift`). Matching files and
//! folders never reach a model: they are left out of command-bar listings and searches (and of
//! the panel context), AI preview refuses them, and Explain hides their paths.
//!
//! One pattern per line, `*` and `?` as wildcards, case-insensitive:
//! - `~/.ssh` or `/etc/ssl/private`: that path and everything inside it (`~` is the home folder
//!   on the side the file is on: this computer or the server);
//! - `config/secrets`: those consecutive folder names anywhere in a path;
//! - `*.pem`, `.env`, `backup*`: any file or folder with a matching name, and everything inside it.

pub const DEFAULT_PATTERNS: &[&str] = &["~/.ssh", "~/.gnupg", "*.pem", "*.key", ".env", ".env.*", "backup*"];

/// What replaces an excluded path in text sent to a model.
pub const PLACEHOLDER: &str = "[excluded by stscp]";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiExclusions {
    patterns: Vec<String>,
}

pub fn default_patterns() -> Vec<String> {
    DEFAULT_PATTERNS.iter().map(|p| p.to_string()).collect()
}

/// Patterns from the Settings text: one per line, blank lines and `#` comments ignored.
pub fn parse_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

impl AiExclusions {
    pub fn new(patterns: &[String]) -> Self {
        Self {
            patterns: patterns
                .iter()
                .map(|p| p.trim().trim_end_matches('/').to_string())
                .filter(|p| !p.is_empty() && !p.contains('\0'))
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Whether `path` (absolute, or a bare name) is excluded. `home` is the home folder on the
    /// side the path belongs to; `~` patterns are skipped while it is unknown.
    pub fn excludes(&self, path: &str, home: Option<&str>) -> bool {
        let parts = components(path);
        if parts.is_empty() {
            return false;
        }
        self.patterns.iter().any(|pattern| {
            let anchored = if pattern == "~" || pattern.starts_with("~/") {
                let Some(home) = home else { return false };
                Some(format!("{}/{}", home.trim_end_matches('/'), pattern.trim_start_matches('~')))
            } else if pattern.starts_with('/') {
                Some(pattern.clone())
            } else {
                None
            };
            match anchored {
                // An absolute path is only compared with absolute paths.
                Some(anchored) => {
                    let wanted = components(&anchored);
                    path.starts_with('/') && !wanted.is_empty() && matches_at(&wanted, &parts, 0)
                }
                None => {
                    let wanted = components(pattern);
                    !wanted.is_empty()
                        && parts.len() >= wanted.len()
                        && (0..=parts.len() - wanted.len()).any(|start| matches_at(&wanted, &parts, start))
                }
            }
        })
    }

    /// Replaces excluded paths and names in free text (an error message) with `PLACEHOLDER`.
    /// Words are checked against every given home folder.
    pub fn redact(&self, text: &str, homes: &[&str]) -> String {
        if self.is_empty() {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut word = String::new();
        let flush = |word: &mut String, out: &mut String| {
            if !word.is_empty() {
                out.push_str(&self.redact_word(word, homes));
                word.clear();
            }
        };
        for c in text.chars() {
            if c.is_whitespace() {
                flush(&mut word, &mut out);
                out.push(c);
            } else {
                word.push(c);
            }
        }
        flush(&mut word, &mut out);
        out
    }

    fn redact_word(&self, word: &str, homes: &[&str]) -> String {
        let core = word
            .trim_start_matches(|c: char| "'\"`([{<".contains(c))
            .trim_end_matches(|c: char| "'\"`)]}>,;:.!?".contains(c));
        if core.is_empty() {
            return word.to_string();
        }
        // `user@host:/path` (scp) carries the path after the first colon.
        let path = match core.find(":/") {
            Some(at) => &core[at + 1..],
            None => core,
        };
        let hit = self.excludes(path, None) || homes.iter().any(|home| self.excludes(path, Some(home)));
        if hit {
            word.replacen(path, PLACEHOLDER, 1)
        } else {
            word.to_string()
        }
    }
}

fn components(path: &str) -> Vec<&str> {
    path.split('/').filter(|c| !c.is_empty() && *c != ".").collect()
}

fn matches_at(wanted: &[&str], parts: &[&str], start: usize) -> bool {
    parts.len() >= start + wanted.len() && wanted.iter().zip(&parts[start..]).all(|(p, c)| glob(p, c))
}

/// `*` (any run) and `?` (one character), ignoring case.
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(patterns: &[&str]) -> AiExclusions {
        AiExclusions::new(&patterns.iter().map(|p| p.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn globs_ignore_case_and_match_whole_names() {
        assert!(glob("*.pem", "Server.PEM"));
        assert!(glob("backup*", "backup-2026.tar"));
        assert!(glob("id_?sa", "id_rsa"));
        assert!(!glob("*.pem", "pem.txt"));
        assert!(!glob(".env", ".envrc"));
        assert!(glob("a*b*c", "aXbYbZc"));
    }

    #[test]
    fn home_paths_names_and_folder_sequences() {
        let exclusions = AiExclusions::new(&default_patterns());
        let home = Some("/home/u");
        assert!(exclusions.excludes("/home/u/.ssh", home));
        assert!(exclusions.excludes("/home/u/.ssh/id_ed25519", home));
        assert!(!exclusions.excludes("/home/u/.sshrc", home));
        // `~` is the home of that side only.
        assert!(!exclusions.excludes("/home/other/.ssh/config", home));
        assert!(!exclusions.excludes("/home/u/.ssh", None));
        assert!(exclusions.excludes("/srv/app/.env", home));
        assert!(exclusions.excludes("/srv/app/.env.production", home));
        assert!(exclusions.excludes("/etc/ssl/site.KEY", home));
        assert!(exclusions.excludes("/var/backups/backup-1/db.sql", home));
        assert!(exclusions.excludes("backup.tar", None));
        assert!(!exclusions.excludes("/srv/app/main.rs", home));

        let custom = list(&["/etc/ssl/private/", "config/secrets", "  ", "~"]);
        assert!(custom.excludes("/etc/ssl/private/a.pem", None));
        assert!(!custom.excludes("/etc/ssl/privateX", None));
        assert!(custom.excludes("/srv/app/config/secrets/db.yml", None));
        assert!(!custom.excludes("/srv/app/config/public", None));
        assert!(custom.excludes("/home/u/notes.txt", home));
        assert!(!custom.excludes("/srv/notes.txt", home));
        assert!(AiExclusions::new(&[]).is_empty());
    }

    #[test]
    fn parses_settings_text() {
        assert_eq!(parse_lines("~/.ssh\n\n  *.pem  \n# comment\n.env\n"), ["~/.ssh", "*.pem", ".env"]);
    }

    #[test]
    fn redacts_paths_and_names_in_messages() {
        let exclusions = AiExclusions::new(&default_patterns());
        let message = "rm: cannot remove '/home/u/.ssh/id_rsa': Permission denied\n\
                       scp: tester@host:/srv/app/.env: No such file\nCannot read backup.tar. Other /srv/ok.txt";
        let redacted = exclusions.redact(message, &["/home/u"]);
        assert_eq!(
            redacted,
            "rm: cannot remove '[excluded by stscp]': Permission denied\n\
             scp: tester@host:[excluded by stscp]: No such file\nCannot read [excluded by stscp]. Other /srv/ok.txt"
        );
        assert_eq!(AiExclusions::default().redact("/home/u/.ssh", &["/home/u"]), "/home/u/.ssh");
    }
}
