// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! All Commands (Ctrl+Shift+P; port of `CommandPaletteView.swift`): every command of the window
//! in one searchable list, so the toolbar and menus can stay small. Typing filters by name and
//! keywords; Enter runs the first match. No AI: the plain-words command bar is Ctrl+K.

use gtk::glib;
use gtk::prelude::*;

/// A command: its name, the shortcut shown, the action it runs and extra words that find it.
pub struct Command {
    pub title: &'static str,
    pub keys: &'static str,
    pub action: &'static str,
    pub keywords: &'static str,
}

const fn c(title: &'static str, keys: &'static str, action: &'static str, keywords: &'static str) -> Command {
    Command { title, keys, action, keywords }
}

pub const COMMANDS: &[Command] = &[
    c("Copy to the Other Panel", "F5", "win.copy", "upload download transfer"),
    c("Move to the Other Panel", "F6", "win.move", "upload download transfer"),
    c("View in Editor", "F3", "win.view", "open read"),
    c("Edit (Upload on Save)", "F4", "win.edit", "open change"),
    c("Rename", "F2", "win.rename", "name"),
    c("Rename Items (Batch)", "Shift+F2", "win.batch-rename", "rename many regex pattern"),
    c("New Folder", "F7", "win.new-folder", "mkdir directory create"),
    c("Delete", "F8", "win.delete", "remove trash rm"),
    c("Refresh", "Ctrl+R", "win.refresh", "reload"),
    c("Show Hidden Files", "Ctrl+H", "win.toggle-hidden", "dotfiles"),
    c("Quick View", "Ctrl+Y", "win.quick-view", "preview image log"),
    c("Permissions…", "", "win.permissions", "chmod mode rights"),
    c("Versions of This File…", "Ctrl+Shift+V", "win.versions", "history restore older backup diff compare overwritten"),
    c("Compare & Sync Folders…", "Ctrl+Shift+C", "win.compare-folders", "synchronize diff mirror"),
    c("Copy to Another Server…", "Ctrl+Shift+X", "win.relay", "server to server transfer relay migrate"),
    c("Send to Servers…", "Ctrl+Shift+U", "win.send-many", "deploy multiple servers upload many"),
    c("Undo Last Server Change", "Ctrl+Alt+Z", "win.undo", "revert restore"),
    c("Operation Log", "", "win.operation-log", "history journal undo"),
    c("Empty Server Trash…", "", "win.empty-trash", "delete permanently"),
    c("Open Terminal", "Ctrl+Shift+T", "win.terminal", "shell ssh console"),
    c("Site Manager", "Ctrl+Shift+S", "win.site-manager", "connect servers hosts"),
    c("Disconnect", "Ctrl+Shift+D", "win.disconnect", "close connection"),
    c("Focus Local Panel", "Ctrl+1", "win.focus-local", "left"),
    c("Focus Remote Panel", "Ctrl+2", "win.focus-remote", "right"),
    c("New Tab", "Ctrl+T", "win.new-tab", "open"),
    c("Close Tab", "Ctrl+W", "win.close-tab", ""),
    c("Next Tab", "Ctrl+Page Down", "win.next-tab", "switch"),
    c("Previous Tab", "Ctrl+Page Up", "win.previous-tab", "switch"),
    c("Command Bar (AI)", "Ctrl+K", "win.command-bar", "assistant ask plain words"),
    c("Smart Search (AI)", "Ctrl+Shift+F", "win.smart-search", "find assistant"),
    c("AI Preview", "Shift+F3", "win.ai-preview", "summarize explain compare assistant"),
    c("What Takes Space on the Server?", "", "win.server-space", "disk usage du cleanup assistant"),
    c("Duplicates and Junk", "", "win.duplicates", "identical cleanup assistant"),
    c("What Happened Then? (Logs)", "", "win.log-window", "logs time assistant"),
    c("Activity Summary", "", "win.activity-summary", "tips statistics"),
    c("Show or Hide the Function Key Bar", "", "win.toggle-function-bar", "buttons bottom layout"),
    c("Keyboard Shortcuts", "Ctrl+?", "win.shortcuts", "keys help"),
    c("Settings", "Ctrl+,", "app.settings", "preferences options"),
    c("New Window", "Ctrl+N", "app.new-window", ""),
];

/// How well `query` matches: words must all appear (title or keywords); a title that starts
/// with the query ranks first. `None` when it does not match.
pub fn score(query: &str, command: &Command) -> Option<u32> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(0);
    }
    let title = command.title.to_lowercase();
    let haystack = format!("{title} {} {}", command.keywords, command.keys.to_lowercase());
    if !query.split_whitespace().all(|word| haystack.contains(word)) {
        return None;
    }
    Some(if title.starts_with(&query) {
        0
    } else if title.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&query)) {
        1
    } else if title.contains(&query) {
        2
    } else {
        3
    })
}

/// The matching commands, best first, keeping the list order among equals.
pub fn filter(query: &str) -> Vec<&'static Command> {
    let mut found: Vec<(u32, usize, &Command)> =
        COMMANDS.iter().enumerate().filter_map(|(i, c)| score(query, c).map(|s| (s, i, c))).collect();
    found.sort_by_key(|(s, i, _)| (*s, *i));
    found.into_iter().map(|(_, _, c)| c).collect()
}

pub fn show(parent: &gtk::ApplicationWindow) {
    let window = gtk::Window::builder()
        .title("All Commands")
        .transient_for(parent)
        .modal(true)
        .decorated(false)
        .default_width(520)
        .default_height(420)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(10);
    content.set_margin_bottom(10);
    content.set_margin_start(10);
    content.set_margin_end(10);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Type a command…"));
    content.append(&search);
    let list = gtk::ListBox::new();
    list.set_activate_on_single_click(true);
    let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).build();
    content.append(&scroll);
    let hint = gtk::Label::new(Some("Enter runs the selected command · Esc closes · Ctrl+K asks the assistant in plain words"));
    hint.add_css_class("dim-label");
    hint.add_css_class("caption");
    content.append(&hint);
    window.set_child(Some(&content));

    let shown: std::rc::Rc<std::cell::RefCell<Vec<&'static Command>>> = Default::default();
    let fill = {
        let (list, shown) = (list.clone(), shown.clone());
        move |query: &str| {
            while let Some(row) = list.row_at_index(0) {
                list.remove(&row);
            }
            let found = filter(query);
            for command in &found {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.set_margin_top(6);
                row.set_margin_bottom(6);
                row.set_margin_start(6);
                row.set_margin_end(6);
                let title = gtk::Label::new(Some(command.title));
                title.set_xalign(0.0);
                title.set_hexpand(true);
                let keys = gtk::Label::new(Some(command.keys));
                keys.add_css_class("dim-label");
                row.append(&title);
                row.append(&keys);
                list.append(&row);
            }
            if let Some(first) = list.row_at_index(0) {
                list.select_row(Some(&first));
            }
            *shown.borrow_mut() = found;
        }
    };
    fill("");
    let run = {
        let (window, parent, shown) = (window.clone(), parent.clone(), shown.clone());
        std::rc::Rc::new(move |index: usize| {
            let Some(command) = shown.borrow().get(index).copied() else { return };
            window.close();
            let (group, name) = command.action.split_once('.').unwrap_or(("win", command.action));
            let parent = parent.clone();
            // After the palette is gone, so dialogs open over the main window.
            glib::idle_add_local_once(move || {
                if group == "app" {
                    if let Some(app) = parent.application() {
                        app.activate_action(name, None);
                    }
                } else {
                    gtk::prelude::ActionGroupExt::activate_action(&parent, name, None);
                }
            });
        })
    };
    {
        let run = run.clone();
        list.connect_row_activated(move |_, row| run(row.index() as usize));
    }
    {
        let list = list.clone();
        search.connect_search_changed(move |entry| fill(&entry.text()));
        let run = run.clone();
        let list_for_enter = list.clone();
        search.connect_activate(move |_| {
            let index = list_for_enter.selected_row().map(|r| r.index()).unwrap_or(0);
            run(index.max(0) as usize);
        });
        // Up and Down move through the list while typing.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, _| {
            let step = match key {
                gtk::gdk::Key::Down => 1,
                gtk::gdk::Key::Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            let current = list.selected_row().map(|r| r.index()).unwrap_or(0);
            if let Some(row) = list.row_at_index((current + step).max(0)) {
                list.select_row(Some(&row));
                row.grab_focus();
                list.grab_focus();
            }
            glib::Propagation::Stop
        });
        search.add_controller(keys);
    }
    {
        let window = window.clone();
        search.connect_stop_search(move |_| window.close());
    }
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);
    window.present();
    search.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_commands_by_title_keyword_and_shortcut() {
        assert_eq!(filter("").len(), COMMANDS.len());
        assert_eq!(filter("chmod")[0].action, "win.permissions");
        assert_eq!(filter("ver")[0].action, "win.versions");
        assert_eq!(filter("server to server")[0].action, "win.relay");
        assert_eq!(filter("f5")[0].action, "win.copy");
        assert_eq!(filter("new")[0].action, "win.new-folder");
        assert!(filter("zzzz").is_empty());
        // Every command has a unique action.
        let mut actions: Vec<&str> = COMMANDS.iter().map(|c| c.action).collect();
        actions.sort();
        actions.dedup();
        assert_eq!(actions.len(), COMMANDS.len());
    }
}
