// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Copy to Another Server (port of `RelayView.swift`): picks the target server (a connection
//! open in another tab, or a saved site) and folder for the remote panel's selection.

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;

use crate::multi_server;
use crate::site::SiteProfile;
use crate::ssh::SshSession;
use crate::util::name_list;

#[derive(Clone)]
pub enum Target {
    /// A connection open in another tab.
    Open { label: String, session: Arc<SshSession> },
    Site(SiteProfile),
}

impl Target {
    fn label(&self) -> String {
        match self {
            Target::Open { label, .. } => format!("{label} (open in a tab)"),
            Target::Site(site) => format!("{} — {}", site.name, site.subtitle()),
        }
    }
}

/// `on_copy` gets the target, the password typed (password sites), and the folder as typed.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    source: &str,
    names: &[String],
    targets: Vec<Target>,
    folder: &str,
    on_copy: impl Fn(Target, Option<String>, String) + 'static,
) {
    let window = gtk::Window::builder()
        .title("Copy to Another Server")
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .default_width(520)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);
    let title = gtk::Label::new(Some(&format!("Copy {} from {source} to:", name_list(names))));
    title.add_css_class("title-4");
    title.set_wrap(true);
    title.set_xalign(0.0);
    content.append(&title);
    if targets.is_empty() {
        let none = gtk::Label::new(Some("Add another site in the Site Manager first (Ctrl+Shift+S)."));
        none.set_xalign(0.0);
        content.append(&none);
    }
    let labels: Vec<String> = targets.iter().map(Target::label).collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let target_drop = gtk::DropDown::from_strings(&label_refs);
    content.append(&target_drop);
    let folder_entry = gtk::Entry::new();
    folder_entry.set_text(folder);
    folder_entry.set_placeholder_text(Some("Folder on the target server (~ is its home folder)"));
    content.append(&folder_entry);
    let password = gtk::PasswordEntry::new();
    password.set_show_peek_icon(true);
    password.set_placeholder_text(Some("Password for the target server"));
    content.append(&password);
    let note = gtk::Label::new(Some(
        "The data streams from one server to the other through this computer without being stored on it. Items \
         that already exist on the target are skipped, never replaced. Both servers need tar.",
    ));
    note.set_wrap(true);
    note.set_xalign(0.0);
    note.add_css_class("dim-label");
    note.add_css_class("caption");
    content.append(&note);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let copy = gtk::Button::with_label("Copy");
    copy.add_css_class("suggested-action");
    copy.set_sensitive(!targets.is_empty());
    row.append(&cancel);
    row.append(&copy);
    content.append(&row);
    window.set_child(Some(&content));
    window.set_default_widget(Some(&copy));

    let targets = Rc::new(targets);
    let update_password = {
        let (targets, password, target_drop) = (targets.clone(), password.clone(), target_drop.clone());
        move || {
            let needs = match targets.get(target_drop.selected() as usize) {
                Some(Target::Site(site)) => multi_server::needs_password(site),
                _ => false,
            };
            password.set_visible(needs);
        }
    };
    update_password();
    target_drop.connect_selected_notify(move |_| update_password());
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let window = window.clone();
        copy.connect_clicked(move |_| {
            let Some(target) = targets.get(target_drop.selected() as usize).cloned() else { return };
            let typed = password.text().to_string();
            let typed = if password.is_visible() && !typed.is_empty() { Some(typed) } else { None };
            let folder = folder_entry.text().to_string();
            window.close();
            on_copy(target, typed, folder);
        });
    }
    window.present();
}
