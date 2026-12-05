// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! A minimal Claude API client (port of `ClaudeClient.swift`): one HTTPS `POST /v1/messages`
//! through `http.rs`. Every call blocks; the UI runs it on a worker thread (see
//! `background::blocking`).
//!
//! The API key comes from `ANTHROPIC_API_KEY` or from `~/.config/stscp/anthropic-api-key`
//! (owner-only). It travels only in the request header, never in a process argument.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::site::{config_dir, write_private_atomic};

pub const MODEL: &str = "claude-opus-5-5";
const HOST: &str = "api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
/// Lets the API rerun a declined request on a fallback model (`fallbacks: "default"`).
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
pub const ENV_KEY: &str = "ANTHROPIC_API_KEY";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    Saved,
    Missing,
}

pub fn key_path() -> PathBuf {
    config_dir().join("anthropic-api-key")
}

fn environment_key() -> Option<String> {
    std::env::var(ENV_KEY).ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

fn saved_key() -> Option<String> {
    std::fs::read_to_string(key_path()).ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

/// The environment wins, like the official SDKs and CLI.
pub fn api_key() -> Option<String> {
    environment_key().or_else(saved_key)
}

pub fn key_source() -> KeySource {
    if environment_key().is_some() {
        KeySource::Environment
    } else if saved_key().is_some() {
        KeySource::Saved
    } else {
        KeySource::Missing
    }
}

/// A key goes into an HTTP header, so anything but visible ASCII is refused.
pub fn is_plausible_key(key: &str) -> bool {
    !key.is_empty() && key.len() < 512 && key.bytes().all(|b| b.is_ascii_graphic())
}

/// Saves the key with owner-only permissions; an empty key removes the file.
pub fn save_key(key: &str) -> io::Result<()> {
    let key = key.trim();
    if key.is_empty() {
        return match std::fs::remove_file(key_path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if !is_plausible_key(key) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The API key contains invalid characters."));
    }
    write_private_atomic(&key_path(), format!("{key}\n").as_bytes())
}

/// Sends a JSON body and returns the HTTP status and the response body.
pub type Transport = Arc<dyn Fn(&str, &[u8]) -> Result<(u16, Vec<u8>), String> + Send + Sync>;

pub struct Client {
    key: String,
    transport: Transport,
    retry_delay: Duration,
}

impl Client {
    /// `None` when no key is configured.
    pub fn from_settings() -> Option<Arc<Self>> {
        let key = api_key()?;
        Some(Arc::new(Self { key, transport: Arc::new(https_post), retry_delay: Duration::from_secs(2) }))
    }

    #[cfg(test)]
    pub fn with_transport(transport: Transport) -> Arc<Self> {
        Arc::new(Self { key: "test-key".into(), transport, retry_delay: Duration::ZERO })
    }

    /// Adds the model and the refusal fallback, then posts to `/v1/messages`. Overloads and
    /// rate limits are retried twice; other errors come back as a readable message.
    pub fn send(&self, mut body: Value) -> Result<Value, String> {
        if !is_plausible_key(&self.key) {
            return Err("The Anthropic API key contains invalid characters. Check it in Settings.".into());
        }
        body["model"] = json!(MODEL);
        body["fallbacks"] = json!("default");
        let data = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let outcome = (self.transport)(&self.key, &data);
            let retryable = match &outcome {
                Ok((status, _)) => matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529),
                Err(_) => true,
            };
            if retryable && attempt <= 2 {
                std::thread::sleep(self.retry_delay * attempt);
                continue;
            }
            let (status, response) = outcome.map_err(|e| format!("Cannot reach the Claude API: {e}"))?;
            let value: Value = serde_json::from_slice(&response).unwrap_or(Value::Null);
            if status == 200 {
                return Ok(value);
            }
            let detail = value["error"]["message"].as_str().unwrap_or("").to_string();
            return Err(match status {
                401 => "The Anthropic API key was rejected. Check it in Settings.".into(),
                403 => format!("This API key may not use {MODEL}. {detail}"),
                429 => "The Claude API rate limit was reached. Try again in a minute.".into(),
                529 | 503 => "The Claude API is overloaded right now. Try again shortly.".into(),
                _ if detail.is_empty() => format!("The Claude API returned HTTP {status}."),
                _ => format!("Claude API error ({status}): {detail}"),
            });
        }
    }
}

/// The text blocks of a response, joined.
pub fn response_text(response: &Value) -> String {
    response["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The user's language for answers, e.g. `pl_PL` (glib reads LANGUAGE, LC_ALL, LC_MESSAGES, LANG).
pub fn user_language() -> String {
    gtk::glib::language_names()
        .into_iter()
        .map(|name| name.split('.').next().unwrap_or_default().to_string())
        .find(|name| !name.is_empty() && name != "C" && name != "POSIX")
        .unwrap_or_else(|| "en".into())
}

// MARK: - HTTPS

fn https_post(key: &str, body: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let endpoint = crate::http::Endpoint { tls: true, host: HOST.into(), port: 443, base_path: String::new() };
    let headers = [("x-api-key", key), ("anthropic-version", API_VERSION), ("anthropic-beta", FALLBACK_BETA)];
    // Planning turns can think a while.
    crate::http::request(&endpoint, "POST", "/v1/messages", &headers, Some(body), Duration::from_secs(300))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn retries_overloads_and_reports_api_errors() {
        let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
        let answers = Arc::new(Mutex::new(vec![
            (529, r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#),
            (200, r#"{"content":[{"type":"thinking","thinking":""},{"type":"text","text":" Hi "}]}"#),
        ]));
        let client = {
            let (bodies, answers) = (bodies.clone(), answers.clone());
            Client::with_transport(Arc::new(move |key, body| {
                assert_eq!(key, "test-key");
                bodies.lock().unwrap().push(serde_json::from_slice(body).unwrap());
                let (status, text) = answers.lock().unwrap().remove(0);
                Ok((status, text.as_bytes().to_vec()))
            }))
        };
        let response = client.send(json!({"max_tokens": 10, "messages": []})).unwrap();
        assert_eq!(response_text(&response), "Hi");
        let sent = bodies.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["model"], MODEL);
        assert_eq!(sent[0]["fallbacks"], "default");

        let rejected = Client::with_transport(Arc::new(|_, _| {
            Ok((400, br#"{"error":{"message":"messages: bad shape"}}"#.to_vec()))
        }));
        assert_eq!(rejected.send(json!({})).unwrap_err(), "Claude API error (400): messages: bad shape");
        let unauthorized = Client::with_transport(Arc::new(|_, _| Ok((401, Vec::new()))));
        assert!(unauthorized.send(json!({})).unwrap_err().contains("rejected"));
        let offline = Client::with_transport(Arc::new(|_, _| Err("no network".into())));
        assert_eq!(offline.send(json!({})).unwrap_err(), "Cannot reach the Claude API: no network");
    }

    #[test]
    fn keys_must_be_header_safe() {
        assert!(is_plausible_key("sk-ant-api03-abc_DEF"));
        assert!(!is_plausible_key("sk-ant\r\nX-Injected: 1"));
        assert!(!is_plausible_key("with space"));
        assert!(!is_plausible_key(""));
    }
}
