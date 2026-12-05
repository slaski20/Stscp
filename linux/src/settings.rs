// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! App preferences in `~/.config/stscp/settings.json` (port of `TransferSettings`,
//! `EditorSettings` and `TerminalSettings`, which use user defaults on macOS).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::site::{config_dir, write_private_atomic};

pub const DEFAULT_PARALLEL_TRANSFERS: u32 = 3;
pub const PARALLEL_RANGE: std::ops::RangeInclusive<u32> = 1..=4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    /// Parallel transfers share the SSH master connection; the default stays well below
    /// sshd's usual `MaxSessions` (10) even with progress polling and panel listings.
    pub parallel_transfers: u32,
    /// gzip for folder (`tar`) transfers: helps on slow links with compressible data.
    pub compress_folder_transfers: bool,
    /// Desktop application id (e.g. `org.gnome.TextEditor.desktop`); `None` = system default.
    pub editor_app_id: Option<String>,
    /// A known terminal id (see `launchers::KNOWN_TERMINALS`) or an executable path;
    /// `None` = the first installed known terminal.
    pub terminal: Option<String>,
    /// Which model answers the command bar and Explain.
    pub ai_provider: AiProvider,
    /// Ollama server, e.g. `http://localhost:11434`.
    pub ollama_url: String,
    /// An installed Ollama model with tool support, e.g. `qwen3:8b`.
    pub ollama_model: String,
    /// Files and folders that never reach a model (see `ai_exclusions`).
    pub ai_exclusions: Vec<String>,
    /// Keep the old content of a server file before an upload replaces it (see `versions`).
    pub keep_versions: bool,
    /// Compare SHA-256 sums of both copies after each file transfer.
    pub verify_transfers: bool,
    /// The F3–F8 button bar at the bottom; the keys work either way.
    pub show_function_bar: bool,
    /// Text next to the toolbar icons.
    pub toolbar_labels: bool,
}

pub const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiProvider {
    /// Anthropic's Claude API (needs an API key).
    #[default]
    Claude,
    /// A local (or self-hosted) model served by Ollama.
    Ollama,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            parallel_transfers: DEFAULT_PARALLEL_TRANSFERS,
            compress_folder_transfers: false,
            editor_app_id: None,
            terminal: None,
            ai_provider: AiProvider::Claude,
            ollama_url: DEFAULT_OLLAMA_URL.into(),
            ollama_model: String::new(),
            ai_exclusions: crate::ai_exclusions::default_patterns(),
            keep_versions: true,
            verify_transfers: true,
            show_function_bar: false,
            toolbar_labels: false,
        }
    }
}

fn clamp(value: u32) -> u32 {
    value.clamp(*PARALLEL_RANGE.start(), *PARALLEL_RANGE.end())
}

type Listener = Rc<dyn Fn(&Preferences)>;

/// Shared by every window; changes are saved at once and announced to listeners.
pub struct Settings {
    path: PathBuf,
    prefs: RefCell<Preferences>,
    listeners: RefCell<Vec<Listener>>,
}

impl Settings {
    pub fn load(path: Option<PathBuf>) -> Rc<Self> {
        let path = path.unwrap_or_else(|| config_dir().join("settings.json"));
        let mut prefs: Preferences =
            std::fs::read(&path).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default();
        prefs.parallel_transfers = clamp(prefs.parallel_transfers);
        Rc::new(Self { path, prefs: RefCell::new(prefs), listeners: RefCell::new(Vec::new()) })
    }

    pub fn get(&self) -> Preferences {
        self.prefs.borrow().clone()
    }

    pub fn update(&self, change: impl FnOnce(&mut Preferences)) {
        let snapshot = {
            let mut prefs = self.prefs.borrow_mut();
            let before = prefs.clone();
            change(&mut prefs);
            prefs.parallel_transfers = clamp(prefs.parallel_transfers);
            if *prefs == before {
                return;
            }
            prefs.clone()
        };
        if let Ok(data) = serde_json::to_vec_pretty(&snapshot) {
            let _ = write_private_atomic(&self.path, &data);
        }
        let listeners: Vec<Listener> = self.listeners.borrow().clone();
        for listener in listeners {
            listener(&snapshot);
        }
    }

    pub fn connect_changed(&self, listener: impl Fn(&Preferences) + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_clamp_and_persist() {
        let path = std::env::temp_dir().join(format!("stscp-settings-{}.json", crate::site::new_id()));
        let settings = Settings::load(Some(path.clone()));
        assert_eq!(settings.get().parallel_transfers, DEFAULT_PARALLEL_TRANSFERS);
        assert!(!settings.get().compress_folder_transfers);
        settings.update(|p| p.parallel_transfers = 9);
        assert_eq!(settings.get().parallel_transfers, 4);
        settings.update(|p| {
            p.parallel_transfers = 0;
            p.compress_folder_transfers = true;
            p.editor_app_id = Some("missing-editor.desktop".into());
            p.terminal = Some("/opt/missing-terminal".into());
            p.ai_provider = AiProvider::Ollama;
            p.ollama_model = "qwen3:8b".into();
        });
        let reloaded = Settings::load(Some(path.clone())).get();
        assert_eq!(reloaded.parallel_transfers, 1);
        assert!(reloaded.compress_folder_transfers);
        assert_eq!(reloaded.editor_app_id.as_deref(), Some("missing-editor.desktop"));
        assert_eq!(reloaded.terminal.as_deref(), Some("/opt/missing-terminal"));
        assert_eq!((reloaded.ai_provider, reloaded.ollama_model.as_str()), (AiProvider::Ollama, "qwen3:8b"));
        assert_eq!(reloaded.ollama_url, DEFAULT_OLLAMA_URL);
        assert_eq!(reloaded.ai_exclusions, crate::ai_exclusions::default_patterns());
        settings.update(|p| p.ai_exclusions = vec!["*.secret".into()]);
        assert_eq!(Settings::load(Some(path.clone())).get().ai_exclusions, ["*.secret"]);
        let stored = String::from_utf8(std::fs::read(&path).unwrap()).unwrap();
        assert!(stored.contains("\"aiProvider\": \"ollama\""));
        std::fs::remove_file(path).unwrap();
    }
}
