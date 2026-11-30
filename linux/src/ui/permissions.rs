// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The Permissions dialog (chmod): read, write and execute for owner, group and others, plus
//! the octal form, kept in sync. Port of `PermissionsView.swift`.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;

use crate::permissions;

const CLASSES: [(&str, u32); 3] = [("Owner", 6), ("Group", 3), ("Others", 0)];
const RIGHTS: [(&str, u32); 3] = [("Read", 4), ("Write", 2), ("Execute", 1)];

/// Shows the dialog; `on_apply` gets the chosen mode (12 bits) when the user presses Apply.
pub fn show(parent: &impl IsA<gtk::Window>, message: &str, initial_mode: u32, on_apply: impl Fn(u32) + 'static) {
    let window = gtk::Window::builder()
        .title("Permissions")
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

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(20);
    content.set_margin_bottom(20);
    content.set_margin_start(20);
    content.set_margin_end(20);
    let heading = gtk::Label::new(Some("Permissions"));
    heading.add_css_class("title-3");
    heading.set_xalign(0.0);
    content.append(&heading);
    let text = gtk::Label::new(Some(message));
    text.set_wrap(true);
    text.set_xalign(0.0);
    text.set_max_width_chars(60);
    content.append(&text);

    let grid = gtk::Grid::new();
    grid.set_row_spacing(6);
    grid.set_column_spacing(18);
    for (column, (right, _)) in RIGHTS.iter().enumerate() {
        let label = gtk::Label::new(Some(right));
        label.add_css_class("dim-label");
        grid.attach(&label, column as i32 + 1, 0, 1, 1);
    }
    let mut checks: Vec<(gtk::CheckButton, u32)> = Vec::new();
    for (row, (class, shift)) in CLASSES.iter().enumerate() {
        let label = gtk::Label::new(Some(class));
        label.set_xalign(0.0);
        grid.attach(&label, 0, row as i32 + 1, 1, 1);
        for (column, (right, bit)) in RIGHTS.iter().enumerate() {
            let check = gtk::CheckButton::new();
            check.set_halign(gtk::Align::Center);
            check.set_tooltip_text(Some(&format!("{class}: {}", right.to_lowercase())));
            grid.attach(&check, column as i32 + 1, row as i32 + 1, 1, 1);
            checks.push((check, bit << shift));
        }
    }
    content.append(&grid);

    let octal_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    octal_row.append(&gtk::Label::new(Some("Octal")));
    let entry = gtk::Entry::new();
    entry.set_max_length(4);
    entry.set_width_chars(6);
    entry.set_activates_default(true);
    entry.add_css_class("monospace");
    let symbolic = gtk::Label::new(None);
    symbolic.add_css_class("monospace");
    symbolic.add_css_class("dim-label");
    octal_row.append(&entry);
    octal_row.append(&symbolic);
    content.append(&octal_row);
    let hint = gtk::Label::new(Some("Enter up to four octal digits (0–7), e.g. 644 or 755."));
    hint.add_css_class("error");
    hint.set_xalign(0.0);
    hint.set_visible(false);
    content.append(&hint);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.set_margin_top(8);
    let cancel = gtk::Button::with_label("Cancel");
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&apply);
    content.append(&buttons);
    window.set_child(Some(&content));
    window.set_default_widget(Some(&apply));

    let checks = Rc::new(checks);
    // Programmatic updates of one control must not echo back from the other.
    let updating = Rc::new(Cell::new(false));
    let show_mode = {
        let (checks, symbolic) = (checks.clone(), symbolic.clone());
        move |mode: u32| {
            for (check, bit) in checks.iter() {
                check.set_active(mode & bit != 0);
            }
            symbolic.set_text(&permissions::symbolic(mode));
        }
    };
    {
        let (entry, hint, apply, updating, show_mode) = (entry.clone(), hint.clone(), apply.clone(), updating.clone(), show_mode.clone());
        entry.clone().connect_changed(move |_| {
            let parsed = permissions::parse_octal(&entry.text());
            hint.set_visible(parsed.is_none());
            apply.set_sensitive(parsed.is_some());
            if updating.get() {
                return;
            }
            if let Some(mode) = parsed {
                updating.set(true);
                show_mode(mode);
                updating.set(false);
            }
        });
    }
    for (check, bit) in checks.iter() {
        let (entry, symbolic, updating, bit) = (entry.clone(), symbolic.clone(), updating.clone(), *bit);
        check.connect_toggled(move |check| {
            if updating.get() {
                return;
            }
            // Special bits typed into the octal field are kept.
            let current = permissions::parse_octal(&entry.text()).unwrap_or(0);
            let mode = if check.is_active() { current | bit } else { current & !bit };
            updating.set(true);
            entry.set_text(&permissions::octal(mode));
            symbolic.set_text(&permissions::symbolic(mode));
            updating.set(false);
        });
    }
    updating.set(true);
    entry.set_text(&permissions::octal(initial_mode));
    show_mode(initial_mode & permissions::MASK);
    updating.set(false);

    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (window, entry) = (window.clone(), entry.clone());
        apply.connect_clicked(move |_| {
            let Some(mode) = permissions::parse_octal(&entry.text()) else { return };
            window.close();
            on_apply(mode);
        });
    }
    window.present();
    entry.grab_focus();
}
