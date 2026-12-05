// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Small modal dialogs built from plain windows, so they work on GTK 4.6 (Ubuntu 22.04),
//! which has neither `AlertDialog` nor `FileDialog`.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    Normal,
    Suggested,
    Destructive,
    Cancel,
}

fn dialog_window(parent: &impl IsA<gtk::Window>, title: &str) -> gtk::Window {
    let window = gtk::Window::builder()
        .title(title)
        .modal(true)
        .transient_for(parent)
        .resizable(false)
        .destroy_with_parent(true)
        .default_width(420)
        .build();
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);
    window
}

fn body(title: &str, message: &str) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(20);
    content.set_margin_bottom(20);
    content.set_margin_start(20);
    content.set_margin_end(20);
    let heading = gtk::Label::new(Some(title));
    heading.add_css_class("title-3");
    heading.set_wrap(true);
    heading.set_xalign(0.0);
    content.append(&heading);
    if !message.is_empty() {
        let text = gtk::Label::new(Some(message));
        text.set_wrap(true);
        text.set_xalign(0.0);
        text.set_selectable(true);
        text.set_max_width_chars(60);
        content.append(&text);
    }
    content
}

/// Asks with several buttons; `on_choice` gets the index pressed, or `None` when dismissed.
pub fn choose(
    parent: &impl IsA<gtk::Window>,
    title: &str,
    message: &str,
    buttons: &[(&str, ButtonStyle)],
    on_choice: impl Fn(Option<usize>) + 'static,
) {
    let window = dialog_window(parent, title);
    let content = body(title, message);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    row.set_margin_top(8);
    let answered = Rc::new(Cell::new(false));
    let on_choice = Rc::new(on_choice);
    let mut default_button = None;
    for (index, (label, style)) in buttons.iter().enumerate() {
        let button = gtk::Button::with_label(label);
        match style {
            ButtonStyle::Suggested => {
                button.add_css_class("suggested-action");
                default_button = Some(button.clone());
            }
            ButtonStyle::Destructive => button.add_css_class("destructive-action"),
            _ => {}
        }
        let (window, answered, on_choice) = (window.clone(), answered.clone(), on_choice.clone());
        let is_cancel = *style == ButtonStyle::Cancel;
        button.connect_clicked(move |_| {
            answered.set(true);
            window.close();
            on_choice(if is_cancel { None } else { Some(index) });
        });
        row.append(&button);
    }
    content.append(&row);
    window.set_child(Some(&content));
    window.connect_close_request(move |_| {
        if !answered.replace(true) {
            on_choice(None);
        }
        glib::Propagation::Proceed
    });
    window.present();
    if let Some(button) = default_button {
        button.grab_focus();
    }
}

pub fn message(parent: &impl IsA<gtk::Window>, title: &str, text: &str) {
    choose(parent, title, text, &[("OK", ButtonStyle::Suggested)], |_| {});
}

/// A single-line text prompt, e.g. for Rename and New Folder.
pub fn text_input(
    parent: &impl IsA<gtk::Window>,
    title: &str,
    message: &str,
    initial: &str,
    confirm: &str,
    on_confirm: impl Fn(String) + 'static,
) {
    let window = dialog_window(parent, title);
    let content = body(title, message);
    let entry = gtk::Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    content.append(&entry);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    row.set_margin_top(8);
    let cancel = gtk::Button::with_label("Cancel");
    let ok = gtk::Button::with_label(confirm);
    ok.add_css_class("suggested-action");
    row.append(&cancel);
    row.append(&ok);
    content.append(&row);
    window.set_child(Some(&content));
    window.set_default_widget(Some(&ok));
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (window, entry) = (window.clone(), entry.clone());
        ok.connect_clicked(move |_| {
            let text = entry.text().to_string();
            window.close();
            on_confirm(text);
        });
    }
    window.present();
    entry.grab_focus();
    // Select the name without its extension, like file managers do.
    let stem = Path::new(initial).file_stem().map(|s| s.to_string_lossy().chars().count()).unwrap_or(0);
    let end = if initial.starts_with('.') || stem == 0 { -1 } else { stem as i32 };
    entry.select_region(0, end);
}

/// Picks one existing file; `executable_hint` only changes the title wording.
#[allow(deprecated)]
pub fn choose_file(parent: &impl IsA<gtk::Window>, title: &str, initial_dir: Option<&Path>, on_file: impl Fn(PathBuf) + 'static) {
    let chooser = gtk::FileChooserNative::new(
        Some(title),
        Some(parent),
        gtk::FileChooserAction::Open,
        Some("Choose"),
        Some("Cancel"),
    );
    chooser.set_modal(true);
    if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
        let _ = chooser.set_current_folder(Some(&gio::File::for_path(dir)));
    }
    // The native dialog must stay alive until it answers; the closure owns the last reference.
    let keep = Rc::new(std::cell::RefCell::new(Some(chooser.clone())));
    chooser.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            if let Some(path) = dialog.file().and_then(|f| f.path()) {
                on_file(path);
            }
        }
        keep.borrow_mut().take();
    });
    chooser.show();
}
