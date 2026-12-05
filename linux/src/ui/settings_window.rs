// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Preferences window (Ctrl+,): editor, terminal, transfers and the assistant (port of
//! `SettingsView`). Explanations live in the README, so the window stays short.

use std::rc::Rc;

use gtk::gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;

use crate::background::blocking;
use crate::claude;
use crate::launchers::{self, TerminalChoice};
use crate::llm;
use crate::settings::{AiProvider, Preferences, Settings, DEFAULT_OLLAMA_URL, PARALLEL_RANGE};
use crate::ui::dialogs;

fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_xalign(0.0);
    label.set_margin_top(12);
    label
}

fn footnote(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    label.set_wrap(true);
    label.set_xalign(0.0);
    label.set_max_width_chars(60);
    label
}

/// A label with a switch bound to one preference.
fn switch_row(
    settings: &Rc<Settings>,
    text: &str,
    get: impl Fn(&Preferences) -> bool,
    set: impl Fn(&mut Preferences, bool) + 'static,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let label = gtk::Label::new(Some(text));
    label.set_hexpand(true);
    label.set_xalign(0.0);
    let switch = gtk::Switch::new();
    switch.set_active(get(&settings.get()));
    let settings = settings.clone();
    switch.connect_active_notify(move |switch| {
        let active = switch.is_active();
        settings.update(|p| set(p, active));
    });
    row.append(&label);
    row.append(&switch);
    row
}

pub fn show(parent: &impl IsA<gtk::Window>, settings: Rc<Settings>) {
    let window = gtk::Window::builder()
        .title("Settings")
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(500)
        .resizable(false)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(12);
    content.set_margin_bottom(20);
    content.set_margin_start(20);
    content.set_margin_end(20);

    // Editor
    content.append(&heading("Editor for viewing (F3) and editing (F4) files"));
    let editors = launchers::editor_choices();
    let mut editor_names: Vec<String> = vec!["System default".into()];
    if let Some(default) = editors.first() {
        editor_names[0] = format!("System default ({})", default.display_name());
    }
    editor_names.extend(editors.iter().map(|a| a.display_name().to_string()));
    let editor_ids: Vec<Option<String>> =
        std::iter::once(None).chain(editors.iter().map(|a| a.id().map(|s| s.to_string()))).collect();
    let refs: Vec<&str> = editor_names.iter().map(String::as_str).collect();
    let editor_drop = gtk::DropDown::from_strings(&refs);
    let current_editor = settings.get().editor_app_id;
    let selected = editor_ids.iter().position(|id| *id == current_editor && id.is_some()).unwrap_or(0);
    editor_drop.set_selected(selected as u32);
    {
        let settings = settings.clone();
        editor_drop.connect_selected_notify(move |drop| {
            let id = editor_ids.get(drop.selected() as usize).cloned().flatten();
            settings.update(|p| p.editor_app_id = id);
        });
    }
    content.append(&editor_drop);

    // Terminal
    content.append(&heading("Terminal for Open Terminal (Ctrl+Shift+T)"));
    let terminal_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let terminal_drop = gtk::DropDown::from_strings(&[]);
    terminal_drop.set_hexpand(true);
    let choose = gtk::Button::with_label("Choose…");
    terminal_row.append(&terminal_drop);
    terminal_row.append(&choose);
    content.append(&terminal_row);
    let fill_terminals = {
        let (settings, terminal_drop) = (settings.clone(), terminal_drop.clone());
        Rc::new(move || {
            let mut values: Vec<String> = launchers::installed_terminals().iter().map(|t| t.id.to_string()).collect();
            let current = launchers::resolve_terminal(&settings.get());
            if let Some(TerminalChoice::Custom(path)) = &current {
                values.push(path.clone());
            }
            let names: Vec<String> = values
                .iter()
                .map(|v| {
                    let choice = if launchers::KNOWN_TERMINALS.iter().any(|t| t.id == v) {
                        TerminalChoice::Known(launchers::KNOWN_TERMINALS.iter().find(|t| t.id == v).unwrap().id)
                    } else {
                        TerminalChoice::Custom(v.clone())
                    };
                    launchers::terminal_display_name(&choice)
                })
                .collect();
            let model = gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>());
            terminal_drop.set_model(Some(&model));
            let selected = current.and_then(|c| {
                let key = match c {
                    TerminalChoice::Known(id) => id.to_string(),
                    TerminalChoice::Custom(path) => path,
                };
                values.iter().position(|v| *v == key)
            });
            terminal_drop.set_selected(selected.map_or(gtk::INVALID_LIST_POSITION, |s| s as u32));
            values
        })
    };
    let values = Rc::new(std::cell::RefCell::new(fill_terminals()));
    {
        let (settings, values) = (settings.clone(), values.clone());
        terminal_drop.connect_selected_notify(move |drop| {
            if let Some(value) = values.borrow().get(drop.selected() as usize).cloned() {
                settings.update(|p| p.terminal = Some(value));
            }
        });
    }
    {
        let (settings, window, values, fill) = (settings.clone(), window.clone(), values.clone(), fill_terminals.clone());
        choose.connect_clicked(move |_| {
            let (settings, values, fill) = (settings.clone(), values.clone(), fill.clone());
            dialogs::choose_file(&window, "Choose Terminal", Some(std::path::Path::new("/usr/bin")), move |path| {
                settings.update(|p| p.terminal = Some(path.to_string_lossy().into_owned()));
                let refreshed = fill();
                *values.borrow_mut() = refreshed;
            });
        });
    }

    // Transfers
    content.append(&heading("Transfers"));
    let parallel_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let parallel_label = gtk::Label::new(Some("Parallel transfers"));
    parallel_label.set_hexpand(true);
    parallel_label.set_xalign(0.0);
    let parallel = gtk::SpinButton::with_range(*PARALLEL_RANGE.start() as f64, *PARALLEL_RANGE.end() as f64, 1.0);
    parallel.set_value(settings.get().parallel_transfers as f64);
    {
        let settings = settings.clone();
        parallel.connect_value_changed(move |spin| {
            let value = spin.value_as_int().max(1) as u32;
            settings.update(|p| p.parallel_transfers = value);
        });
    }
    parallel_row.append(&parallel_label);
    parallel_row.append(&parallel);
    content.append(&parallel_row);

    let compress_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let compress_label = gtk::Label::new(Some("Compress folder transfers (gzip)"));
    compress_label.set_hexpand(true);
    compress_label.set_xalign(0.0);
    let compress = gtk::Switch::new();
    compress.set_active(settings.get().compress_folder_transfers);
    {
        let settings = settings.clone();
        compress.connect_active_notify(move |switch| {
            let active = switch.is_active();
            settings.update(|p| p.compress_folder_transfers = active);
        });
    }
    compress_row.append(&compress_label);
    compress_row.append(&compress);
    content.append(&compress_row);
    content.append(&switch_row(
        &settings,
        "Keep versions of replaced server files",
        |p| p.keep_versions,
        |p, on| p.keep_versions = on,
    ));
    content.append(&footnote(&format!(
        "Before an upload replaces a file on the server, its old content is kept in ~/{}/versions (the newest {} per \
         file): Undo puts it back, and right-click > Versions… compares and restores older ones.",
        crate::ssh::TRASH_FOLDER,
        crate::versions::KEPT
    )));
    content.append(&switch_row(&settings, "Verify transfers with SHA-256", |p| p.verify_transfers, |p, on| {
        p.verify_transfers = on
    }));
    content.append(&footnote(
        "After each file transfer, both copies are compared by SHA-256; a difference fails the transfer, and a move keeps its source.",
    ));

    // Layout
    content.append(&heading("Window"));
    content.append(&switch_row(&settings, "Show the function key bar (F3–F8)", |p| p.show_function_bar, |p, on| {
        p.show_function_bar = on
    }));
    content.append(&switch_row(&settings, "Show labels on toolbar buttons", |p| p.toolbar_labels, |p, on| {
        p.toolbar_labels = on
    }));
    // Assistant
    content.append(&heading("Assistant (command bar Ctrl+K and Explain)"));
    let provider_drop = gtk::DropDown::from_strings(&[&format!("Claude ({})", claude::MODEL), "Ollama (local model)"]);
    provider_drop.set_selected(if settings.get().ai_provider == AiProvider::Ollama { 1 } else { 0 });
    content.append(&provider_drop);

    // Claude: the API key.
    let claude_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let key_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let key_entry = gtk::PasswordEntry::new();
    key_entry.set_show_peek_icon(true);
    key_entry.set_hexpand(true);
    key_entry.set_placeholder_text(Some("Anthropic API key (sk-ant-…)"));
    let save_key = gtk::Button::with_label("Save");
    let remove_key = gtk::Button::with_label("Remove");
    key_row.append(&key_entry);
    key_row.append(&save_key);
    key_row.append(&remove_key);
    claude_box.append(&key_row);
    let key_status = footnote("");
    claude_box.append(&key_status);
    content.append(&claude_box);
    let show_key_status = {
        let (key_status, remove_key) = (key_status.clone(), remove_key.clone());
        Rc::new(move |note: Option<String>| {
            let text = match claude::key_source() {
                claude::KeySource::Environment => format!("Using {} from the environment.", claude::ENV_KEY),
                claude::KeySource::Saved => "Key saved (readable only by you).".to_string(),
                claude::KeySource::Missing => "No key yet.".into(),
            };
            remove_key.set_sensitive(claude::key_source() == claude::KeySource::Saved);
            key_status.set_text(&note.map(|n| format!("{n} {text}")).unwrap_or(text));
        })
    };
    show_key_status(None);
    {
        let (entry, show) = (key_entry.clone(), show_key_status.clone());
        let save = Rc::new(move || {
            let key = entry.text().trim().to_string();
            if key.is_empty() {
                return;
            }
            match claude::save_key(&key) {
                Ok(()) => {
                    entry.set_text("");
                    show(Some("Saved.".into()));
                }
                Err(error) => show(Some(format!("Not saved: {error}"))),
            }
        });
        let on_activate = save.clone();
        key_entry.connect_activate(move |_| on_activate());
        save_key.connect_clicked(move |_| save());
    }
    {
        let show = show_key_status.clone();
        remove_key.connect_clicked(move |_| match claude::save_key("") {
            Ok(()) => show(Some("Removed.".into())),
            Err(error) => show(Some(format!("Not removed: {error}"))),
        });
    }

    // Ollama: server address and model.
    let ollama_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let url_entry = gtk::Entry::new();
    url_entry.set_text(&settings.get().ollama_url);
    url_entry.set_placeholder_text(Some(DEFAULT_OLLAMA_URL));
    let model_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let model_entry = gtk::Entry::new();
    model_entry.set_hexpand(true);
    model_entry.set_text(&settings.get().ollama_model);
    model_entry.set_placeholder_text(Some("Model with tool support, e.g. qwen3:8b"));
    let models_button = gtk::MenuButton::new();
    models_button.set_label("Installed…");
    let models_popover = gtk::Popover::new();
    let models_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    models_popover.set_child(Some(&models_list));
    models_button.set_popover(Some(&models_popover));
    model_row.append(&model_entry);
    model_row.append(&models_button);
    let ollama_status = footnote("");
    ollama_box.append(&url_entry);
    ollama_box.append(&model_row);
    ollama_box.append(&ollama_status);
    content.append(&ollama_box);
    {
        let settings = settings.clone();
        url_entry.connect_changed(move |entry| {
            let url = entry.text().trim().to_string();
            settings.update(|p| p.ollama_url = if url.is_empty() { DEFAULT_OLLAMA_URL.into() } else { url });
        });
    }
    {
        let settings = settings.clone();
        model_entry.connect_changed(move |entry| {
            let model = entry.text().trim().to_string();
            settings.update(|p| p.ollama_model = model);
        });
    }
    // Opening the list asks the server which models it has.
    {
        let (settings, list, status, model_entry, popover) =
            (settings.clone(), models_list.clone(), ollama_status.clone(), model_entry.clone(), models_popover.clone());
        models_popover.connect_show(move |_| {
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            list.append(&gtk::Label::new(Some("Loading…")));
            let url = settings.get().ollama_url;
            let (list, status, model_entry, popover) = (list.clone(), status.clone(), model_entry.clone(), popover.clone());
            glib::spawn_future_local(async move {
                let result = blocking(move || llm::ollama_models(&url)).await;
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                match result {
                    Ok(names) if names.is_empty() => {
                        list.append(&gtk::Label::new(Some("No models. Install one with `ollama pull qwen3:8b`.")));
                    }
                    Ok(names) => {
                        status.set_text(&format!("Connected: {} model(s) installed.", names.len()));
                        for name in names {
                            let button = gtk::Button::with_label(&name);
                            button.add_css_class("flat");
                            let (model_entry, popover) = (model_entry.clone(), popover.clone());
                            button.connect_clicked(move |_| {
                                model_entry.set_text(&name);
                                popover.popdown();
                            });
                            list.append(&button);
                        }
                    }
                    Err(error) => {
                        list.append(&gtk::Label::new(Some("Cannot reach the server.")));
                        status.set_text(&error);
                    }
                }
            });
        });
    }
    // Exclusion list: saved on every edit, one pattern per line.
    content.append(&heading("Never send to the AI"));
    let exclusions_view = gtk::TextView::new();
    exclusions_view.set_monospace(true);
    exclusions_view.set_wrap_mode(gtk::WrapMode::None);
    exclusions_view.set_top_margin(4);
    exclusions_view.set_bottom_margin(4);
    exclusions_view.set_left_margin(6);
    exclusions_view.buffer().set_text(&settings.get().ai_exclusions.join("\n"));
    let exclusions_scroll = gtk::ScrolledWindow::new();
    exclusions_scroll.set_min_content_height(110);
    exclusions_scroll.set_child(Some(&exclusions_view));
    exclusions_scroll.add_css_class("frame");
    content.append(&exclusions_scroll);
    {
        let settings = settings.clone();
        exclusions_view.buffer().connect_changed(move |buffer| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            settings.update(|p| p.ai_exclusions = crate::ai_exclusions::parse_lines(&text));
        });
    }
    content.append(&footnote("Details and what is sent where: see docs/assistant.md and docs/privacy.md."));

    let show_provider = {
        let (claude_box, ollama_box) = (claude_box.clone(), ollama_box.clone());
        move |ollama: bool| {
            claude_box.set_visible(!ollama);
            ollama_box.set_visible(ollama);
        }
    };
    show_provider(settings.get().ai_provider == AiProvider::Ollama);
    {
        let settings = settings.clone();
        provider_drop.connect_selected_notify(move |drop| {
            let ollama = drop.selected() == 1;
            settings.update(|p| p.ai_provider = if ollama { AiProvider::Ollama } else { AiProvider::Claude });
            show_provider(ollama);
        });
    }

    window.set_child(Some(&content));
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);
    window.present();
}
