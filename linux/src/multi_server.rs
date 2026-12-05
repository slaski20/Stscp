// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Working with servers other than the one in the panel (port of `MultiServer.swift`): Copy to
//! Another Server (a file or folder from the connected server straight to a second one) and
//! Send to Servers (local files to several servers at once, with a preview per server).
//! Pure logic plus the blocking connect; the windows are in `ui/relay.rs` and `ui/send_many.rs`.

use std::sync::Arc;

use crate::remote_path;
use crate::site::{session_passwords, AuthMethod, SiteProfile};
use crate::ssh::{ItemKind, SshSession};
use crate::versions::{self, DiffLine};

/// A target folder as typed: empty or `~` is the home folder, `~/x` and relative paths are
/// below it, absolute paths stay.
pub fn resolve_folder(input: &str, home: &str) -> String {
    let input = input.trim();
    match input {
        "" | "~" => home.to_string(),
        _ => match input.strip_prefix("~/") {
            Some(rest) => remote_path::resolve(rest, home),
            None => remote_path::resolve(input, home),
        },
    }
}

/// The password to use for `profile`: typed now, or remembered from this app session.
pub fn password_for(profile: &SiteProfile, typed: &str) -> Option<String> {
    if profile.auth_method != AuthMethod::Password {
        return None;
    }
    if !typed.is_empty() {
        return Some(typed.to_string());
    }
    session_passwords::get(&profile.id)
}

/// Whether the site needs a password typed in the window (none remembered).
pub fn needs_password(profile: &SiteProfile) -> bool {
    profile.auth_method == AuthMethod::Password && session_passwords::get(&profile.id).is_none()
}

/// Opens a separate connection to `profile` and returns it with the remote home folder. Blocking.
pub fn connect(profile: &SiteProfile, password: Option<&str>) -> Result<(Arc<SshSession>, String), String> {
    let session = SshSession::new();
    session.connect(profile, password).map_err(|e| format!("{}: {e}", profile.name))?;
    match session.remote_home_directory() {
        Ok(home) => Ok((session, home)),
        Err(error) => {
            session.disconnect();
            Err(format!("{}: {error}", profile.name))
        }
    }
}

/// One local item and what sending it to one server would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    pub name: String,
    pub remote_path: String,
    pub is_directory: bool,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Create,
    /// Replaces a file (its old content is kept as a version); the line changes when both are text.
    Replace(Option<(usize, usize)>),
    /// A folder is merged into the existing one.
    Merge,
    /// A file where a folder would go, or the other way round: always skipped.
    TypeDiffers,
}

impl Planned {
    pub fn sends(&self) -> bool {
        self.action != Action::TypeDiffers
    }
}

/// What to do with each item, from the kinds found on the server.
pub fn plan(names: &[(String, bool)], folder: &str, kinds: &[ItemKind]) -> Vec<Planned> {
    names
        .iter()
        .zip(kinds)
        .map(|((name, is_directory), kind)| {
            let action = match (kind, is_directory) {
                (ItemKind::Missing, _) => Action::Create,
                (ItemKind::Directory, true) => Action::Merge,
                (ItemKind::File, false) => Action::Replace(None),
                _ => Action::TypeDiffers,
            };
            Planned { name: name.clone(), remote_path: remote_path::join(folder, name), is_directory: *is_directory, action }
        })
        .collect()
}

/// Line changes between the server's text and the local text, if both are text.
pub fn change_counts(server: &str, local: &str) -> Option<(usize, usize)> {
    if versions::is_binary(server) || versions::is_binary(local) {
        return None;
    }
    versions::diff(server, local, 0).map(|lines: Vec<DiffLine>| versions::stats(&lines))
}

/// One line per item for the preview, e.g. `app.conf: replace (+3 −1)`.
pub fn describe(items: &[Planned]) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let what = match &item.action {
                Action::Create => "new".to_string(),
                Action::Replace(Some((0, 0))) => "replace (identical content)".to_string(),
                Action::Replace(Some((added, removed))) => format!("replace (+{added} −{removed} lines)"),
                Action::Replace(None) => "replace (old version kept)".to_string(),
                Action::Merge => "merge into the existing folder".to_string(),
                Action::TypeDiffers => "skipped: a file and a folder have this name".to_string(),
            };
            format!("{}: {what}", item.name)
        })
        .collect()
}

/// Names taken on the target server, for Copy to Another Server (which never overwrites).
pub fn taken(names: &[String], kinds: &[ItemKind]) -> Vec<String> {
    names.iter().zip(kinds).filter(|(_, k)| **k != ItemKind::Missing).map(|(n, _)| n.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_typed_folders_against_home() {
        assert_eq!(resolve_folder("", "/home/u"), "/home/u");
        assert_eq!(resolve_folder(" ~ ", "/home/u"), "/home/u");
        assert_eq!(resolve_folder("~/www/../app", "/home/u"), "/home/u/app");
        assert_eq!(resolve_folder("backup", "/home/u"), "/home/u/backup");
        assert_eq!(resolve_folder("/srv/www/", "/home/u"), "/srv/www");
    }

    #[test]
    fn plans_and_describes_each_item() {
        let names = vec![
            ("new.txt".to_string(), false),
            ("app.conf".to_string(), false),
            ("site".to_string(), true),
            ("clash".to_string(), true),
        ];
        let kinds = [ItemKind::Missing, ItemKind::File, ItemKind::Directory, ItemKind::File];
        let mut items = plan(&names, "/srv", &kinds);
        assert_eq!(items[1].remote_path, "/srv/app.conf");
        assert_eq!(items.iter().filter(|i| i.sends()).count(), 3);
        items[1].action = Action::Replace(change_counts("a\nb\n", "a\nc\nd\n"));
        let lines = describe(&items);
        assert_eq!(lines[0], "new.txt: new");
        assert_eq!(lines[1], "app.conf: replace (+2 −1 lines)");
        assert!(lines[3].contains("skipped"));
        assert_eq!(change_counts("x\0", "x"), None);
        assert_eq!(taken(&["a".into(), "b".into()], &[ItemKind::Missing, ItemKind::File]), ["b"]);
    }

    #[test]
    fn passwords_come_from_the_window_or_this_session() {
        let site = SiteProfile { auth_method: AuthMethod::Password, ..Default::default() };
        assert!(needs_password(&site));
        assert_eq!(password_for(&site, ""), None);
        session_passwords::set(&site.id, "remembered");
        assert!(!needs_password(&site));
        assert_eq!(password_for(&site, "").as_deref(), Some("remembered"));
        assert_eq!(password_for(&site, "typed").as_deref(), Some("typed"));
        session_passwords::remove(&site.id);
        assert_eq!(password_for(&SiteProfile::default(), "typed"), None);
    }
}
