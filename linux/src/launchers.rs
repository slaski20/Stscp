// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Opening things in other applications: the terminal for Open Terminal, the editor for
//! View (F3), the default app for a file and the file manager for Reveal (port of
//! `TerminalLauncher.swift` and `EditorSettings.swift`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

use crate::settings::Preferences;
use crate::ssh::{runtime_dir, shell_escape, write_private_script};

/// How a terminal is told where to start and what to run. `exec` receives one argument: the
/// path of a one-shot script, so no terminal ever has to parse a command line.
pub struct KnownTerminal {
    pub id: &'static str,
    pub name: &'static str,
    pub workdir: fn(&str) -> Vec<String>,
    pub exec: fn(&str) -> Vec<String>,
}

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Offered in Settings when installed; the first installed one is the default.
pub const KNOWN_TERMINALS: &[KnownTerminal] = &[
    KnownTerminal { id: "gnome-terminal", name: "GNOME Terminal",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&["--", s]) },
    KnownTerminal { id: "ptyxis", name: "Ptyxis",
        workdir: |d| v(&["--new-window", "--working-directory", d]), exec: |s| v(&["--new-window", "--", s]) },
    KnownTerminal { id: "kgx", name: "GNOME Console",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&["--", s]) },
    KnownTerminal { id: "konsole", name: "Konsole",
        workdir: |d| v(&["--workdir", d]), exec: |s| v(&["-e", s]) },
    KnownTerminal { id: "xfce4-terminal", name: "Xfce Terminal",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&["-x", s]) },
    KnownTerminal { id: "tilix", name: "Tilix",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&["-e", s]) },
    KnownTerminal { id: "terminator", name: "Terminator",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&["-x", s]) },
    KnownTerminal { id: "kitty", name: "kitty",
        workdir: |d| v(&["--directory", d]), exec: |s| v(&[s]) },
    KnownTerminal { id: "alacritty", name: "Alacritty",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&["-e", s]) },
    KnownTerminal { id: "wezterm", name: "WezTerm",
        workdir: |d| v(&["start", "--cwd", d]), exec: |s| v(&["start", "--", s]) },
    KnownTerminal { id: "foot", name: "foot",
        workdir: |d| v(&["--working-directory", d]), exec: |s| v(&[s]) },
    KnownTerminal { id: "x-terminal-emulator", name: "System default (x-terminal-emulator)",
        workdir: |_| vec![], exec: |s| v(&["-e", s]) },
    KnownTerminal { id: "xterm", name: "XTerm",
        workdir: |_| vec![], exec: |s| v(&["-e", s]) },
];

pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        return is_executable(&path).then_some(path);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).map(|dir| dir.join(name)).find(|candidate| is_executable(candidate))
    })
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

pub fn installed_terminals() -> Vec<&'static KnownTerminal> {
    KNOWN_TERMINALS.iter().filter(|t| find_executable(t.id).is_some()).collect()
}

/// What Open Terminal launches.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalChoice {
    Known(&'static str),
    /// Any other executable, treated like `x-terminal-emulator`: started in the folder, `-e script`.
    Custom(String),
}

/// The chosen terminal if it is still installed, otherwise the first installed known one.
pub fn resolve_terminal(prefs: &Preferences) -> Option<TerminalChoice> {
    if let Some(chosen) = &prefs.terminal {
        if let Some(known) = KNOWN_TERMINALS.iter().find(|t| t.id == chosen) {
            if find_executable(known.id).is_some() {
                return Some(TerminalChoice::Known(known.id));
            }
        } else if find_executable(chosen).is_some() {
            return Some(TerminalChoice::Custom(chosen.clone()));
        }
    }
    installed_terminals().first().map(|t| TerminalChoice::Known(t.id))
}

pub fn terminal_display_name(choice: &TerminalChoice) -> String {
    match choice {
        TerminalChoice::Known(id) => KNOWN_TERMINALS.iter().find(|t| t.id == *id).map_or(*id, |t| t.name).to_string(),
        TerminalChoice::Custom(path) => {
            Path::new(path).file_name().map_or(path.clone(), |n| n.to_string_lossy().into_owned())
        }
    }
}

const NO_TERMINAL: &str = "Cannot find a terminal application. Choose one in Settings.";

/// The command line for either a local folder or a script, without starting anything.
pub fn terminal_command(choice: &TerminalChoice, folder: Option<&str>, script: Option<&str>) -> (String, Vec<String>) {
    match choice {
        TerminalChoice::Known(id) => {
            let known = KNOWN_TERMINALS.iter().find(|t| t.id == *id).expect("known terminal");
            let mut args = folder.map(|d| (known.workdir)(d)).unwrap_or_default();
            if let Some(script) = script {
                args = (known.exec)(script);
            }
            (known.id.to_string(), args)
        }
        TerminalChoice::Custom(path) => (path.clone(), script.map(|s| v(&["-e", s])).unwrap_or_default()),
    }
}

fn spawn_detached(program: &str, args: &[String], cwd: Option<&Path>) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    // Reaped on a background thread so no zombie process is left behind.
    let mut child = command.spawn().map_err(|e| format!("{program}: {e}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Opens a new terminal window whose shell starts in `folder`.
pub fn open_terminal_in(prefs: &Preferences, folder: &Path) -> Result<(), String> {
    let choice = resolve_terminal(prefs).ok_or(NO_TERMINAL)?;
    let dir = folder.to_string_lossy();
    let (program, args) = terminal_command(&choice, Some(&dir), None);
    spawn_detached(&program, &args, Some(folder))
}

/// The one-shot script deletes itself on start. It holds no secrets: only the ssh arguments
/// and the control socket path.
pub fn command_script(executable: &str, arguments: &[String]) -> String {
    let command: Vec<String> =
        std::iter::once(executable.to_string()).chain(arguments.iter().cloned()).map(|a| shell_escape(&a)).collect();
    format!("#!/bin/sh\nrm -f -- \"$0\"\nexec {}\n", command.join(" "))
}

/// Runs `executable arguments` in a new terminal window.
pub fn run_in_terminal(prefs: &Preferences, executable: &str, arguments: &[String]) -> Result<(), String> {
    let choice = resolve_terminal(prefs).ok_or(NO_TERMINAL)?;
    let script = runtime_dir().join(format!("stscp-terminal-{}", crate::site::new_id()));
    write_private_script(&script, &command_script(executable, arguments)).map_err(|e| e.to_string())?;
    let script_path = script.to_string_lossy().into_owned();
    let (program, args) = terminal_command(&choice, None, Some(&script_path));
    spawn_detached(&program, &args, Some(&glib::home_dir())).inspect_err(|_| {
        let _ = std::fs::remove_file(&script);
    })
}

// MARK: - Editor

/// Applications that can open plain text, with the system default first.
pub fn editor_choices() -> Vec<gio::AppInfo> {
    let mut apps: Vec<gio::AppInfo> = Vec::new();
    let default = gio::AppInfo::default_for_type("text/plain", false);
    for app in default.into_iter().chain(gio::AppInfo::all_for_type("text/plain")) {
        if app.should_show() && !apps.iter().any(|a| a.id() == app.id()) {
            apps.push(app);
        }
    }
    apps
}

/// The chosen editor if it is still installed, otherwise the default text application.
pub fn resolve_editor(prefs: &Preferences) -> Option<gio::AppInfo> {
    if let Some(id) = &prefs.editor_app_id {
        if let Some(app) = gio::AppInfo::all().into_iter().find(|a| a.id().as_deref() == Some(id.as_str())) {
            return Some(app);
        }
    }
    gio::AppInfo::default_for_type("text/plain", false)
}

pub fn open_in_editor(prefs: &Preferences, file: &Path) -> Result<(), String> {
    let app = resolve_editor(prefs).ok_or("Cannot find a text editor. Choose one in Settings.")?;
    app.launch(&[gio::File::for_path(file)], gio::AppLaunchContext::NONE).map_err(|e| e.to_string())
}

/// Opens a local file with its default application (double-click in the local panel).
pub fn open_with_default_app(file: &Path) -> Result<(), String> {
    let uri = gio::File::for_path(file).uri();
    gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE).map_err(|e| e.to_string())
}

/// Shows the item selected in the file manager (freedesktop `FileManager1`), or opens its folder.
pub fn reveal_in_file_manager(file: &Path) {
    let uri = gio::File::for_path(file).uri().to_string();
    let parent = file.parent().map(Path::to_path_buf);
    let fallback = move || {
        if let Some(parent) = &parent {
            let _ = open_with_default_app(parent);
        }
    };
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        fallback();
        return;
    };
    let arguments = (vec![uri], String::new()).to_variant();
    bus.call(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1",
        "ShowItems",
        Some(&arguments),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
        move |result| {
            if result.is_err() {
                fallback();
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_script_quotes_every_argument() {
        let script = command_script("/usr/bin/ssh", &v(&["-p", "22", "a b", "x'y"]));
        assert_eq!(script, "#!/bin/sh\nrm -f -- \"$0\"\nexec '/usr/bin/ssh' '-p' '22' 'a b' 'x'\\''y'\n");
    }

    #[test]
    fn terminal_choice_falls_back_when_missing() {
        let prefs = Preferences { terminal: Some("/opt/missing-terminal".into()), ..Default::default() };
        let resolved = resolve_terminal(&prefs);
        assert_ne!(resolved, Some(TerminalChoice::Custom("/opt/missing-terminal".into())));
        let sh = Preferences { terminal: Some("/bin/sh".into()), ..Default::default() };
        assert_eq!(resolve_terminal(&sh), Some(TerminalChoice::Custom("/bin/sh".into())));
    }

    #[test]
    fn terminals_receive_folder_or_single_script_argument() {
        let (program, args) = terminal_command(&TerminalChoice::Known("gnome-terminal"), Some("/a b"), None);
        assert_eq!((program.as_str(), args), ("gnome-terminal", v(&["--working-directory", "/a b"])));
        let (_, args) = terminal_command(&TerminalChoice::Known("konsole"), None, Some("/run/s"));
        assert_eq!(args, v(&["-e", "/run/s"]));
        let (program, args) = terminal_command(&TerminalChoice::Custom("/opt/term".into()), None, Some("/run/s"));
        assert_eq!((program.as_str(), args), ("/opt/term", v(&["-e", "/run/s"])));
    }
}
