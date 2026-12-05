// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Versions of a server file (port of `FileVersionsView.swift`): the saved versions, newest
//! first, each compared with the current file, and Restore. Read-only until Restore is confirmed.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::background::blocking;
use crate::remote_path;
use crate::ssh::SshSession;
use crate::ui::dialogs::{self, ButtonStyle};
use crate::versions::{self, DiffLine, Version};

/// How much of each side is compared.
const SAMPLE: usize = 512 * 1024;

fn size_text(bytes: u64) -> String {
    glib::format_size(bytes).to_string()
}

/// `on_restore` gets the chosen version's path after the user confirmed.
pub fn show(parent: &impl IsA<gtk::Window>, session: Arc<SshSession>, path: String, on_restore: impl Fn(String) + 'static) {
    let name = remote_path::name(&path);
    let window = gtk::Window::builder()
        .title(format!("Versions of {name}"))
        .transient_for(parent)
        .modal(false)
        .default_width(900)
        .default_height(560)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    for side in [gtk::PositionType::Top, gtk::PositionType::Bottom, gtk::PositionType::Left, gtk::PositionType::Right] {
        match side {
            gtk::PositionType::Top => content.set_margin_top(14),
            gtk::PositionType::Bottom => content.set_margin_bottom(14),
            gtk::PositionType::Left => content.set_margin_start(14),
            _ => content.set_margin_end(14),
        }
    }
    let intro = gtk::Label::new(Some(&format!(
        "{path}\nstscp keeps the old content whenever it replaces this file on the server (the newest {} versions, in \
         ~/{}/versions). Pick a version to see how it differs from the current file.",
        versions::KEPT,
        crate::ssh::TRASH_FOLDER
    )));
    intro.set_wrap(true);
    intro.set_xalign(0.0);
    intro.add_css_class("dim-label");
    content.append(&intro);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    let list_scroll = gtk::ScrolledWindow::builder().child(&list).min_content_width(240).vexpand(true).build();
    let buffer = gtk::TextBuffer::new(None);
    let table = buffer.tag_table();
    let added = gtk::TextTag::builder().name("added").foreground("#26a269").build();
    let removed = gtk::TextTag::builder().name("removed").foreground("#c01c28").build();
    let skipped = gtk::TextTag::builder().name("skipped").foreground("#77767b").style(gtk::pango::Style::Italic).build();
    table.add(&added);
    table.add(&removed);
    table.add(&skipped);
    let text = gtk::TextView::builder().buffer(&buffer).editable(false).monospace(true).cursor_visible(false).build();
    text.set_left_margin(8);
    let text_scroll = gtk::ScrolledWindow::builder().child(&text).hexpand(true).vexpand(true).build();
    let split = gtk::Paned::new(gtk::Orientation::Horizontal);
    split.set_start_child(Some(&list_scroll));
    split.set_end_child(Some(&text_scroll));
    split.set_position(260);
    split.set_vexpand(true);
    content.append(&split);

    let status = gtk::Label::new(Some("Loading versions…"));
    status.set_xalign(0.0);
    status.set_hexpand(true);
    status.add_css_class("dim-label");
    let close = gtk::Button::with_label("Close");
    let restore = gtk::Button::with_label("Restore This Version…");
    restore.add_css_class("suggested-action");
    restore.set_sensitive(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&status);
    row.append(&close);
    row.append(&restore);
    content.append(&row);
    window.set_child(Some(&content));
    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }

    let versions: Rc<RefCell<Vec<Version>>> = Rc::new(RefCell::new(Vec::new()));
    let request = Rc::new(std::cell::Cell::new(0u64));
    let show_text = {
        let buffer = buffer.clone();
        move |lines: &[DiffLine], note: &str| {
            buffer.set_text("");
            let mut end = buffer.end_iter();
            if !note.is_empty() {
                buffer.insert_with_tags_by_name(&mut end, &format!("{note}\n\n"), &["skipped"]);
            }
            if lines.iter().all(|l| matches!(l, DiffLine::Same(_) | DiffLine::Skipped(_))) {
                buffer.insert(&mut end, "This version has the same content as the current file.");
                return;
            }
            for line in lines {
                let (text, tag) = match line {
                    DiffLine::Same(t) => (format!("  {t}\n"), None),
                    DiffLine::Removed(t) => (format!("- {t}\n"), Some("removed")),
                    DiffLine::Added(t) => (format!("+ {t}\n"), Some("added")),
                    DiffLine::Skipped(n) => (format!("  ⋯ {n} unchanged line{}\n", if *n == 1 { "" } else { "s" }), Some("skipped")),
                };
                match tag {
                    Some(tag) => buffer.insert_with_tags_by_name(&mut end, &text, &[tag]),
                    None => buffer.insert(&mut end, &text),
                }
            }
        }
    };
    let show_text = Rc::new(show_text);

    {
        let (versions, session, path, buffer, restore, request, show_text) =
            (versions.clone(), session.clone(), path.clone(), buffer.clone(), restore.clone(), request.clone(), show_text.clone());
        list.connect_row_selected(move |_, row| {
            let Some(index) = row.map(|r| r.index() as usize) else {
                restore.set_sensitive(false);
                return;
            };
            let Some(version) = versions.borrow().get(index).cloned() else { return };
            restore.set_sensitive(true);
            buffer.set_text("Comparing…");
            let id = request.get() + 1;
            request.set(id);
            let (session, path, request, show_text, buffer) =
                (session.clone(), path.clone(), request.clone(), show_text.clone(), buffer.clone());
            glib::spawn_future_local(async move {
                let worker = session.clone();
                let (old, current) = blocking(move || {
                    (worker.read_sample(&version.path, SAMPLE, false), worker.read_sample(&path, SAMPLE, false))
                })
                .await;
                if request.get() != id {
                    return;
                }
                let (old, old_size) = match old {
                    Ok(sample) => sample,
                    Err(error) => {
                        buffer.set_text(&format!("Cannot read this version: {error}"));
                        return;
                    }
                };
                let (current, current_size, note) = match current {
                    Ok((text, size)) => (text, size, String::new()),
                    Err(_) => (String::new(), 0, "The file is not on the server now; everything in the version is shown as removed.".into()),
                };
                if versions::is_binary(&old) || versions::is_binary(&current) {
                    let same = old == current && old_size == current_size;
                    buffer.set_text(&format!(
                        "Binary file: {} (version) and {} (current), {}.",
                        size_text(old_size),
                        size_text(current_size),
                        if same { "same content" } else { "the content differs" }
                    ));
                    return;
                }
                let mut note = note;
                if old_size as usize > SAMPLE || current_size as usize > SAMPLE {
                    note = format!("Only the first {} of each are compared.", size_text(SAMPLE as u64));
                }
                match versions::diff(&old, &current, 3) {
                    // Lines are shown from the version's view: what restoring would change back.
                    Some(lines) => {
                        let (plus, minus) = versions::stats(&lines);
                        let header = format!(
                            "{note}{}Since this version: +{plus} −{minus} lines (− only in the version, + only in the current file).",
                            if note.is_empty() { "" } else { "\n" }
                        );
                        show_text(&lines, &header);
                    }
                    None => buffer.set_text("The files are too long to compare line by line."),
                }
            });
        });
    }

    {
        let (versions, list, window, name, on_restore) = (versions.clone(), list.clone(), window.clone(), name.clone(), Rc::new(on_restore));
        restore.connect_clicked(move |_| {
            let Some(index) = list.selected_row().map(|r| r.index() as usize) else { return };
            let Some(version) = versions.borrow().get(index).cloned() else { return };
            let (window, on_restore) = (window.clone(), on_restore.clone());
            dialogs::choose(
                &window.clone(),
                &format!("Restore {name} from {}?", version.saved),
                "The file on the server gets this version's content. Its current content is kept as a version too, \
                 so Undo (Ctrl+Alt+Z) or this window can bring it back.",
                &[("Cancel", ButtonStyle::Cancel), ("Restore", ButtonStyle::Suggested)],
                move |choice| {
                    if choice.is_some() {
                        on_restore(version.path.clone());
                        window.close();
                    }
                },
            );
        });
    }

    window.present();
    let (list, status) = (list.clone(), status.clone());
    glib::spawn_future_local(async move {
        let result = blocking(move || session.list_versions(&path)).await;
        match result {
            Ok(found) if found.is_empty() => {
                status.set_text("No saved versions yet.");
                show_text(&[], "No versions of this file have been kept yet: stscp saves one whenever it replaces the file on the server.");
            }
            Ok(found) => {
                status.set_text(&format!("{} saved version{}", found.len(), if found.len() == 1 { "" } else { "s" }));
                for version in &found {
                    let label = gtk::Label::new(Some(&format!("{}\n{}", version.saved, size_text(version.size))));
                    label.set_xalign(0.0);
                    label.set_margin_top(4);
                    label.set_margin_bottom(4);
                    label.set_margin_start(6);
                    list.append(&label);
                }
                *versions.borrow_mut() = found;
                if let Some(first) = list.row_at_index(0) {
                    list.select_row(Some(&first));
                }
            }
            Err(error) => status.set_text(&error.to_string()),
        }
    });
}
