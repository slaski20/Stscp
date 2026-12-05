// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Drags between stscp's own panels (port of `DragPayloads.swift`). The drag carries only a
//! token string; the payload stays in this process, so another app (or a stale drag) can
//! never inject paths.

use std::cell::RefCell;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEntry {
    pub path: String,
    pub is_directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: String,
    pub is_directory: bool,
    pub size: Option<u64>,
}

/// Dragged from the remote panel; `connection_token` is the panel's at drag start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotePayload {
    pub entries: Vec<RemoteEntry>,
    pub connection_token: u64,
    /// Identifies the window, since every window numbers its connections separately.
    pub window_id: u64,
}

#[derive(Clone, Debug)]
enum Payload {
    Local(Vec<LocalEntry>),
    Remote(RemotePayload),
}

thread_local! {
    static CURRENT: RefCell<Option<(String, Payload)>> = const { RefCell::new(None) };
}

const LOCAL_PREFIX: &str = "stscp-local-drag:";
const REMOTE_PREFIX: &str = "stscp-remote-drag:";

fn start(prefix: &str, payload: Payload) -> String {
    let token = format!("{prefix}{}", crate::site::new_id());
    CURRENT.with(|c| *c.borrow_mut() = Some((token.clone(), payload)));
    token
}

pub fn start_local(entries: Vec<LocalEntry>) -> String {
    start(LOCAL_PREFIX, Payload::Local(entries))
}

pub fn start_remote(payload: RemotePayload) -> String {
    start(REMOTE_PREFIX, Payload::Remote(payload))
}

fn lookup(token: &str) -> Option<Payload> {
    CURRENT.with(|c| c.borrow().as_ref().filter(|(t, _)| t == token).map(|(_, p)| p.clone()))
}

pub fn local_payload(token: &str) -> Option<Vec<LocalEntry>> {
    match lookup(token) {
        Some(Payload::Local(entries)) if !entries.is_empty() => Some(entries),
        _ => None,
    }
}

pub fn remote_payload(token: &str) -> Option<RemotePayload> {
    match lookup(token) {
        Some(Payload::Remote(payload)) if !payload.entries.is_empty() => Some(payload),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_reads_only_the_drag_in_progress() {
        let token = start_local(vec![LocalEntry { path: "/a".into(), is_directory: false }]);
        assert_eq!(local_payload(&token).unwrap()[0].path, "/a");
        assert!(remote_payload(&token).is_none());
        assert!(local_payload("stscp-local-drag:forged").is_none());
        let remote = start_remote(RemotePayload {
            entries: vec![RemoteEntry { path: "/srv/x".into(), is_directory: true, size: None }],
            connection_token: 7,
            window_id: 1,
        });
        assert!(local_payload(&token).is_none(), "a newer drag replaces the old one");
        assert_eq!(remote_payload(&remote).unwrap().connection_token, 7);
    }
}
