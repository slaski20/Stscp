// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Reads hosts from `~/.ssh/config` for the Site Manager's import (port of `SSHConfigImport.swift`).
//! Follows OpenSSH's rules where they matter for a site: every `Host` block whose patterns match
//! an alias contributes, the first value of a keyword wins (so `Host *` defaults apply last), and
//! `Include` pulls in other files. `Match` blocks are skipped. Only named hosts (no wildcards)
//! become sites.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ai_exclusions::glob;
use crate::site::SiteProfile;

/// One importable host with the settings stscp uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportedHost {
    /// The `Host` alias; becomes the site name.
    pub alias: String,
    /// `HostName`, or the alias itself.
    pub host_name: String,
    pub user: Option<String>,
    pub port: Option<i64>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    /// Settings stscp cannot carry over (e.g. `ProxyCommand`).
    pub notes: Vec<String>,
}

impl ImportedHost {
    /// A new site for this host; `local_user` fills a missing `User`.
    pub fn profile(&self, local_user: &str) -> SiteProfile {
        SiteProfile {
            name: self.alias.clone(),
            host: self.host_name.clone(),
            port: self.port.unwrap_or(22),
            username: self.user.clone().unwrap_or_else(|| local_user.to_string()),
            identity_file: self.identity_file.clone().unwrap_or_default(),
            proxy_jump: self.proxy_jump.clone().unwrap_or_default(),
            ..SiteProfile::default()
        }
    }

    /// Whether a saved site already points at the same account.
    pub fn is_saved(&self, sites: &[SiteProfile], local_user: &str) -> bool {
        let wanted = self.profile(local_user);
        sites.iter().any(|s| {
            s.host.eq_ignore_ascii_case(&wanted.host) && s.username == wanted.username && s.port == wanted.port
        })
    }
}

#[derive(Default)]
struct Block {
    patterns: Vec<String>,
    /// Lower-case keyword → arguments, in file order (repeats kept for `IdentityFile`).
    options: Vec<(String, Vec<String>)>,
}

impl Block {
    fn matches(&self, alias: &str) -> bool {
        let mut matched = false;
        for pattern in &self.patterns {
            if let Some(negated) = pattern.strip_prefix('!') {
                if glob(negated, alias) {
                    return false;
                }
            } else if glob(pattern, alias) {
                matched = true;
            }
        }
        matched
    }
}

struct Parser<'a> {
    home: &'a Path,
    blocks: Vec<Block>,
    /// Names in file order, for a stable list.
    aliases: Vec<String>,
}

const MAX_INCLUDE_DEPTH: usize = 8;

/// Reads `path` (normally `~/.ssh/config`) and the files it includes.
pub fn load(path: &Path, home: &Path) -> Result<Vec<ImportedHost>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    Ok(parse(&text, home))
}

/// Hosts named in `text`, resolved with every block that applies to them.
pub fn parse(text: &str, home: &Path) -> Vec<ImportedHost> {
    let mut parser = Parser { home, blocks: vec![Block { patterns: vec!["*".into()], options: Vec::new() }], aliases: Vec::new() };
    parser.read(text, 0);
    let mut seen = std::collections::HashSet::new();
    let aliases: Vec<String> = parser.aliases.iter().filter(|a| seen.insert(a.to_lowercase())).cloned().collect();
    aliases.iter().map(|alias| parser.resolve(alias)).collect()
}

/// Splits a line into its keyword and arguments (`Key value`, `Key=value`, `"quoted args"`).
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let keyword = line[..end].to_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(stripped) = rest.strip_prefix('=') {
        rest = stripped.trim_start();
    }
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut has_word = false;
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has_word {
                    args.push(std::mem::take(&mut current));
                    has_word = false;
                }
            }
            '#' if !quoted && !has_word => break,
            c => {
                current.push(c);
                has_word = true;
            }
        }
    }
    if has_word {
        args.push(current);
    }
    Some((keyword, args))
}

impl Parser<'_> {
    fn read(&mut self, text: &str, depth: usize) {
        for line in text.lines() {
            let Some((keyword, args)) = split_line(line) else { continue };
            match keyword.as_str() {
                "host" => {
                    for pattern in &args {
                        if !pattern.starts_with('!') && !pattern.contains(['*', '?']) {
                            self.aliases.push(pattern.clone());
                        }
                    }
                    self.blocks.push(Block { patterns: args, options: Vec::new() });
                }
                // Conditions on other things than the name: never applied to an import.
                "match" => self.blocks.push(Block::default()),
                "include" if depth < MAX_INCLUDE_DEPTH => {
                    let enclosing = self.blocks.last().map(|b| b.patterns.clone()).unwrap_or_default();
                    let before = self.blocks.len();
                    for pattern in &args {
                        for file in self.include_files(pattern) {
                            if let Ok(text) = fs::read_to_string(&file) {
                                self.read(&text, depth + 1);
                            }
                        }
                    }
                    // Back in the including file, its block continues.
                    if self.blocks.len() != before {
                        self.blocks.push(Block { patterns: enclosing, options: Vec::new() });
                    }
                }
                _ => {
                    if let Some(block) = self.blocks.last_mut() {
                        block.options.push((keyword, args));
                    }
                }
            }
        }
    }

    /// `Include` paths are relative to `~/.ssh`; a wildcard is allowed in the file name.
    fn include_files(&self, pattern: &str) -> Vec<PathBuf> {
        let path = if let Some(rest) = pattern.strip_prefix("~/") {
            self.home.join(rest)
        } else if pattern.starts_with('/') {
            PathBuf::from(pattern)
        } else {
            self.home.join(".ssh").join(pattern)
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !name.contains(['*', '?']) {
            return vec![path];
        }
        let Some(folder) = path.parent() else { return Vec::new() };
        let mut files: Vec<PathBuf> = fs::read_dir(folder)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter(|e| glob(&name, &e.file_name().to_string_lossy()))
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }

    fn resolve(&self, alias: &str) -> ImportedHost {
        let mut values: HashMap<&str, Vec<String>> = HashMap::new();
        for block in self.blocks.iter().filter(|b| b.matches(alias)) {
            for (keyword, args) in &block.options {
                if !values.contains_key(keyword.as_str()) && !args.is_empty() {
                    values.insert(keyword.as_str(), args.clone());
                }
            }
        }
        let first = |key: &str| values.get(key).and_then(|v| v.first()).cloned();
        let host_name = first("hostname").map(|h| expand_tokens(&h, alias, None, self.home)).unwrap_or_else(|| alias.to_string());
        let user = first("user");
        let identity_file = first("identityfile")
            .filter(|f| !f.eq_ignore_ascii_case("none"))
            .map(|f| expand_tokens(&f, &host_name, user.as_deref(), self.home));
        let proxy_jump = values
            .get("proxyjump")
            .map(|v| v.join(","))
            .filter(|j| !j.eq_ignore_ascii_case("none"));
        let mut notes = Vec::new();
        if first("proxycommand").is_some_and(|c| !c.eq_ignore_ascii_case("none")) && proxy_jump.is_none() {
            notes.push("ProxyCommand is not carried over; set a jump host instead if it uses one.".into());
        }
        ImportedHost {
            alias: alias.to_string(),
            host_name,
            port: first("port").and_then(|p| p.parse().ok()).filter(|p| (1..=65535).contains(p)),
            user,
            identity_file,
            proxy_jump,
            notes,
        }
    }
}

/// `~`, `%h` (host), `%r` (remote user), `%d` (local home), `%u` (local user) and `%%`.
fn expand_tokens(value: &str, host: &str, user: Option<&str>, home: &Path) -> String {
    let home = home.to_string_lossy();
    let local_user = std::env::var("USER").unwrap_or_default();
    let value = match value.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home.trim_end_matches('/')),
        None => value.to_string(),
    };
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(host),
            Some('r') => out.push_str(user.unwrap_or(&local_user)),
            Some('d') => out.push_str(&home),
            Some('u') => out.push_str(&local_user),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
# Personal servers
Host web prod-db
    HostName %h.example.com
    User deploy
    IdentityFile ~/.ssh/id_deploy

Host internal
    HostName=10.0.0.5
    Port 2222
    ProxyJump bastion.example.com

Host bastion
    HostName "bastion.example.com"
    ProxyCommand ssh -W %h:%p gateway

Match host *.corp
    User ignored

Host *.example.org !skip.example.org
    User org-user

Host *
    User fallback
    Port 22
"#;

    #[test]
    fn named_hosts_take_the_first_value_from_every_matching_block() {
        let hosts = parse(CONFIG, Path::new("/home/me"));
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, ["web", "prod-db", "internal", "bastion"]);
        assert_eq!(hosts[0].host_name, "web.example.com");
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].identity_file.as_deref(), Some("/home/me/.ssh/id_deploy"));
        assert_eq!(hosts[1].host_name, "prod-db.example.com");
        assert_eq!(hosts[2].host_name, "10.0.0.5");
        assert_eq!(hosts[2].port, Some(2222));
        assert_eq!(hosts[2].user.as_deref(), Some("fallback"));
        assert_eq!(hosts[2].proxy_jump.as_deref(), Some("bastion.example.com"));
        assert_eq!(hosts[3].host_name, "bastion.example.com");
        assert_eq!(hosts[3].notes.len(), 1);
        let site = hosts[2].profile("me");
        assert_eq!((site.name.as_str(), site.host.as_str(), site.port), ("internal", "10.0.0.5", 2222));
        assert_eq!(site.proxy_jump, "bastion.example.com");
        assert!(site.is_valid());
        assert!(hosts[2].is_saved(&[site], "me"));
        assert!(!hosts[0].is_saved(&[], "me"));
    }

    #[test]
    fn negated_patterns_and_includes() {
        let dir = std::env::temp_dir().join(format!("stscp-ssh-config-{}", std::process::id()));
        let ssh = dir.join(".ssh");
        fs::create_dir_all(ssh.join("config.d")).unwrap();
        fs::write(ssh.join("config.d/work"), "Host build\n  HostName build.example.org\n").unwrap();
        fs::write(ssh.join("config.d/skip"), "Host skip.example.org\n").unwrap();
        let text = "Include config.d/*\nHost *.example.org !skip.example.org\n  User org-user\nHost build\n  User later\n";
        let hosts = parse(text, &dir);
        let build = hosts.iter().find(|h| h.alias == "build").unwrap();
        // `build` matches by alias in the second Host block of the main file, not `*.example.org`.
        assert_eq!(build.user.as_deref(), Some("later"));
        assert_eq!(build.host_name, "build.example.org");
        let skip = hosts.iter().find(|h| h.alias == "skip.example.org").unwrap();
        assert_eq!(skip.user, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn proxy_jump_none_and_comments_are_ignored() {
        let hosts = parse("Host a # comment\n ProxyJump none\n Port nope\n", Path::new("/h"));
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].alias, "a");
        assert_eq!(hosts[0].proxy_jump, None);
        assert_eq!(hosts[0].port, None);
    }
}
