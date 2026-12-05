// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Send to Servers (port of `SendToServersView.swift`): local files and folders to the same
//! folder on several saved sites. Preview connects to each server and shows what would be new,
//! replaced (with line changes for text files) or skipped; nothing is sent before Send.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::background::blocking;
use crate::multi_server::{self, Action, Planned};
use crate::site::{session_passwords, SiteProfile};
use crate::ssh::{ItemKind, SshSession};
use crate::util::name_list;

/// Text files up to this size get line counts in the preview.
const DIFF_LIMIT: u64 = 512 * 1024;

/// A checked server, connected, with what to send there.
pub struct Ready {
    pub session: Arc<SshSession>,
    pub items: Vec<(PathBuf, Planned)>,
}

struct Row {
    site: SiteProfile,
    check: gtk::CheckButton,
    password: gtk::PasswordEntry,
}

/// A connected server, its resolved folder, and the plan per local item.
type Checked = (Arc<SshSession>, String, Vec<(PathBuf, Planned)>);

/// One server's preview, done on a worker thread.
fn check_site(
    site: &SiteProfile,
    password: Option<&str>,
    folder: &str,
    local: &[(PathBuf, bool)],
) -> Result<Checked, String> {
    let (session, home) = multi_server::connect(site, password)?;
    let folder = multi_server::resolve_folder(folder, &home);
    let fail = |message: String| {
        session.disconnect();
        Err(message)
    };
    match session.item_kinds(std::slice::from_ref(&folder)) {
        Ok(kinds) if kinds[0] == ItemKind::Directory => {}
        Ok(_) => return fail(format!("{}: the folder {folder} does not exist.", site.name)),
        Err(error) => return fail(format!("{}: {error}", site.name)),
    }
    let names: Vec<(String, bool)> = local
        .iter()
        .map(|(path, is_dir)| (path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), *is_dir))
        .collect();
    let targets: Vec<String> = names.iter().map(|(n, _)| crate::remote_path::join(&folder, n)).collect();
    let kinds = match session.item_kinds(&targets) {
        Ok(kinds) => kinds,
        Err(error) => return fail(format!("{}: {error}", site.name)),
    };
    let mut planned = multi_server::plan(&names, &folder, &kinds);
    for ((path, _), item) in local.iter().zip(planned.iter_mut()) {
        if item.action != Action::Replace(None) {
            continue;
        }
        let small = std::fs::metadata(path).map(|m| m.len() <= DIFF_LIMIT).unwrap_or(false);
        if !small {
            continue;
        }
        let (Ok(local_text), Ok((server_text, size))) =
            (std::fs::read(path), session.read_sample(&item.remote_path, DIFF_LIMIT as usize, false))
        else {
            continue;
        };
        if size <= DIFF_LIMIT {
            item.action = Action::Replace(multi_server::change_counts(&server_text, &String::from_utf8_lossy(&local_text)));
        }
    }
    let items = local.iter().map(|(p, _)| p.clone()).zip(planned).collect();
    Ok((session, folder, items))
}

/// `on_send` gets the servers to send to, already connected; the caller disconnects them after
/// their transfers. Closing without sending disconnects them here.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    local: Vec<(PathBuf, bool)>,
    sites: Vec<SiteProfile>,
    folder: &str,
    on_send: impl Fn(Vec<Ready>) + 'static,
) {
    let names: Vec<String> =
        local.iter().map(|(p, _)| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
    let window = gtk::Window::builder()
        .title("Send to Servers")
        .transient_for(parent)
        .modal(true)
        .default_width(640)
        .default_height(560)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);
    let title = gtk::Label::new(Some(&format!("Send {} to several servers", name_list(&names))));
    title.add_css_class("title-4");
    title.set_wrap(true);
    title.set_xalign(0.0);
    content.append(&title);

    let sites_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let rows: Rc<Vec<Row>> = Rc::new(
        sites
            .into_iter()
            .map(|site| {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let check = gtk::CheckButton::with_label(&format!("{} — {}", site.name, site.subtitle()));
                check.set_hexpand(true);
                let password = gtk::PasswordEntry::new();
                password.set_placeholder_text(Some("Password"));
                password.set_visible(multi_server::needs_password(&site));
                password.set_width_chars(14);
                row.append(&check);
                row.append(&password);
                sites_box.append(&row);
                Row { site, check, password }
            })
            .collect(),
    );
    if rows.is_empty() {
        sites_box.append(&gtk::Label::new(Some("No saved sites yet: add them in the Site Manager (Ctrl+Shift+S).")));
    }
    let sites_scroll = gtk::ScrolledWindow::builder().child(&sites_box).min_content_height(120).max_content_height(200).build();
    sites_scroll.set_propagate_natural_height(true);
    content.append(&sites_scroll);

    let folder_entry = gtk::Entry::new();
    folder_entry.set_text(folder);
    folder_entry.set_placeholder_text(Some("Folder on every server (~ is the home folder)"));
    content.append(&folder_entry);

    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(
        "Pick the servers and press Preview. stscp connects to each one and shows what would be new, replaced or \
         skipped; nothing is sent before you press Send. Replaced files keep their old version on each server \
         (right-click > Versions… there).",
    );
    let preview = gtk::TextView::builder().buffer(&buffer).editable(false).wrap_mode(gtk::WrapMode::WordChar).build();
    preview.set_left_margin(6);
    let preview_scroll = gtk::ScrolledWindow::builder().child(&preview).vexpand(true).build();
    content.append(&preview_scroll);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let check = gtk::Button::with_label("Preview");
    let send = gtk::Button::with_label("Send");
    send.add_css_class("suggested-action");
    send.set_sensitive(false);
    row.append(&cancel);
    row.append(&check);
    row.append(&send);
    content.append(&row);
    window.set_child(Some(&content));

    let ready: Rc<RefCell<Vec<Ready>>> = Rc::new(RefCell::new(Vec::new()));
    let generation = Rc::new(Cell::new(0u64));
    let sent = Rc::new(Cell::new(false));
    let disconnect_all = {
        let ready = ready.clone();
        move || {
            let sessions: Vec<Arc<SshSession>> = ready.borrow_mut().drain(..).map(|r| r.session).collect();
            if !sessions.is_empty() {
                glib::spawn_future_local(async move {
                    blocking(move || sessions.iter().for_each(|s| s.disconnect())).await;
                });
            }
        }
    };
    let disconnect_all = Rc::new(disconnect_all);
    // Any change to the choice makes the preview stale.
    let invalidate = {
        let (send, generation, disconnect_all) = (send.clone(), generation.clone(), disconnect_all.clone());
        Rc::new(move || {
            generation.set(generation.get() + 1);
            send.set_sensitive(false);
            disconnect_all();
        })
    };
    for row in rows.iter() {
        let invalidate = invalidate.clone();
        row.check.connect_toggled(move |_| invalidate());
    }
    {
        let invalidate = invalidate.clone();
        folder_entry.connect_changed(move |_| invalidate());
    }
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (sent, disconnect_all) = (sent.clone(), disconnect_all.clone());
        window.connect_close_request(move |_| {
            if !sent.get() {
                disconnect_all();
            }
            glib::Propagation::Proceed
        });
    }
    {
        let (rows, folder_entry, buffer, ready, generation, send, local, invalidate) =
            (rows.clone(), folder_entry.clone(), buffer.clone(), ready.clone(), generation.clone(), send.clone(), local.clone(), invalidate.clone());
        check.connect_clicked(move |button| {
            let chosen: Vec<(SiteProfile, Option<String>)> = rows
                .iter()
                .filter(|r| r.check.is_active())
                .map(|r| (r.site.clone(), multi_server::password_for(&r.site, &r.password.text())))
                .collect();
            if chosen.is_empty() {
                buffer.set_text("Pick at least one server.");
                return;
            }
            invalidate();
            let id = generation.get();
            let folder = folder_entry.text().to_string();
            buffer.set_text(&format!("Checking {} server{}…", chosen.len(), if chosen.len() == 1 { "" } else { "s" }));
            button.set_sensitive(false);
            let (buffer, ready, generation, send, local, button) =
                (buffer.clone(), ready.clone(), generation.clone(), send.clone(), local.clone(), button.clone());
            glib::spawn_future_local(async move {
                let work = chosen.clone();
                let results = blocking(move || {
                    let handles: Vec<_> = work
                        .into_iter()
                        .map(|(site, password)| {
                            let (folder, local) = (folder.clone(), local.clone());
                            std::thread::spawn(move || {
                                let result = check_site(&site, password.as_deref(), &folder, &local);
                                (site, password, result)
                            })
                        })
                        .collect();
                    handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>()
                })
                .await;
                button.set_sensitive(true);
                if generation.get() != id {
                    for (_, _, result) in results {
                        if let Ok((session, ..)) = result {
                            blocking(move || session.disconnect()).await;
                        }
                    }
                    return;
                }
                let mut text = Vec::new();
                let mut connected = Vec::new();
                for (site, password, result) in results {
                    match result {
                        Ok((session, folder, items)) => {
                            if let Some(password) = password {
                                session_passwords::set(&site.id, &password);
                            }
                            let planned: Vec<Planned> = items.iter().map(|(_, p)| p.clone()).collect();
                            text.push(format!("{} — {folder}", site.name));
                            text.extend(multi_server::describe(&planned).into_iter().map(|l| format!("    {l}")));
                            connected.push(Ready { session, items });
                        }
                        Err(error) => text.push(format!("{error}\n    nothing will be sent there")),
                    }
                    text.push(String::new());
                }
                let any = connected.iter().any(|r| r.items.iter().any(|(_, p)| p.sends()));
                buffer.set_text(&text.join("\n"));
                *ready.borrow_mut() = connected;
                send.set_sensitive(any);
            });
        });
    }
    {
        let window = window.clone();
        send.connect_clicked(move |_| {
            let servers: Vec<Ready> = ready.borrow_mut().drain(..).collect();
            sent.set(true);
            window.close();
            on_send(servers);
        });
    }
    window.present();
}
