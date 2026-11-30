// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The Compare & Sync window (Ctrl+Shift+C; port of `FolderSyncView.swift`): lists the local and
//! the remote folder of the panels, shows what is missing, newer or different, and what the chosen
//! direction would do with each item. Synchronize asks once more, then hands the plan to the
//! window, which queues the transfers and sends deletes to the trash.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::background::blocking;
use crate::folder_sync::{self, Action, Plan, Row, Status, SyncDirection};
use crate::ssh::SshSession;
use crate::ui::command_bar::assistant_window;
use crate::ui::dialogs::{self, ButtonStyle};
use crate::ui::explain::wrapped_label;

/// At most this many rows are listed; the plan always covers all of them.
const SHOWN_ROWS: usize = 1500;

/// An approved synchronization.
pub struct SyncRun {
    pub local_root: PathBuf,
    pub remote_root: String,
    pub session: Arc<SshSession>,
    pub plan: Plan,
    /// Names skipped inside transferred folders too.
    pub exclude: Vec<String>,
}

struct State {
    window: gtk::Window,
    local_root: PathBuf,
    remote_root: String,
    session: Arc<SshSession>,
    exclude: gtk::Entry,
    direction: gtk::DropDown,
    delete_extra: gtk::CheckButton,
    show_all: gtk::CheckButton,
    list: gtk::ListBox,
    status: gtk::Label,
    summary: gtk::Label,
    sync: gtk::Button,
    rows: RefCell<Vec<Row>>,
    /// Set when a listing was cut off: syncing could then delete what was not listed.
    complete: Cell<bool>,
    request: Cell<u64>,
}

fn format_time(seconds: i64) -> String {
    glib::DateTime::from_unix_local(seconds)
        .ok()
        .and_then(|d| d.format("%Y-%m-%d %H:%M").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn side_text(entry: Option<&folder_sync::TreeEntry>) -> String {
    match entry {
        None => "—".into(),
        Some(e) if e.is_directory => "folder".into(),
        Some(e) => format!("{}, {}", glib::format_size(e.size), format_time(e.modified)),
    }
}

impl State {
    fn direction(&self) -> SyncDirection {
        match self.direction.selected() {
            1 => SyncDirection::Download,
            2 => SyncDirection::Both,
            _ => SyncDirection::Upload,
        }
    }

    fn delete_extra(&self) -> bool {
        self.delete_extra.is_active() && self.direction() != SyncDirection::Both
    }

    fn plan(&self) -> Plan {
        folder_sync::plan(&self.rows.borrow(), self.direction(), self.delete_extra())
    }

    fn compare(self: &Rc<Self>) {
        let request = self.request.get() + 1;
        self.request.set(request);
        self.status.set_text("Comparing…");
        self.sync.set_sensitive(false);
        self.complete.set(false);
        let exclude = folder_sync::parse_exclude(&self.exclude.text());
        let (local_root, remote_root, session) = (self.local_root.clone(), self.remote_root.clone(), self.session.clone());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = blocking(move || {
                let local = folder_sync::list_local(&local_root, &exclude, folder_sync::LIST_LIMIT)?;
                let remote = session
                    .list_tree(&remote_root, &exclude, folder_sync::LIST_LIMIT)
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>((local, remote))
            })
            .await;
            let Some(state) = weak.upgrade() else { return };
            if state.request.get() != request {
                return;
            }
            match result {
                Ok(((local, local_cut), (remote, remote_cut))) => {
                    *state.rows.borrow_mut() = folder_sync::compare(local, remote);
                    state.complete.set(!local_cut && !remote_cut);
                    state.status.set_text(&if local_cut || remote_cut {
                        format!(
                            "One of the folders has more than {} items, so only part of it was compared and it \
                             cannot be synchronized. Compare a smaller folder, or skip large subfolders above.",
                            folder_sync::LIST_LIMIT
                        )
                    } else {
                        String::new()
                    });
                }
                Err(error) => {
                    state.rows.borrow_mut().clear();
                    state.status.set_text(&error);
                }
            }
            state.refresh();
        });
    }

    /// Rebuilds the list and the summary for the current direction.
    fn refresh(&self) {
        self.delete_extra.set_sensitive(self.direction() != SyncDirection::Both);
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let rows = self.rows.borrow();
        let (direction, delete_extra, show_all) = (self.direction(), self.delete_extra(), self.show_all.is_active());
        let visible: Vec<(&Row, Action)> = rows
            .iter()
            .map(|r| (r, r.action(direction, delete_extra)))
            .filter(|(_, a)| show_all || !matches!(a, Action::None | Action::WithFolder(_)))
            .collect();
        for (row, action) in visible.iter().take(SHOWN_ROWS) {
            self.list.append(&row_widget(row, action));
        }
        if visible.len() > SHOWN_ROWS {
            let more = gtk::Label::new(Some(&format!("…and {} more items (all are part of the plan)", visible.len() - SHOWN_ROWS)));
            more.add_css_class("dim-label");
            more.set_margin_top(6);
            more.set_margin_bottom(6);
            self.list.append(&more);
        }
        if visible.is_empty() && !rows.is_empty() {
            let same = gtk::Label::new(Some("Nothing differs. Show identical items to see them."));
            same.add_css_class("dim-label");
            same.set_margin_top(12);
            self.list.append(&same);
        }
        let differing = rows.iter().filter(|r| r.status != Status::Same && r.inside.is_none()).count();
        let plan = folder_sync::plan(&rows, direction, delete_extra);
        let mut summary = vec![format!(
            "{} items compared, {} differ{}.",
            rows.len(),
            differing,
            if differing == 1 { "s" } else { "" }
        )];
        summary.extend(plan.summary());
        self.summary.set_text(&summary.join("\n"));
        self.sync.set_sensitive(self.complete.get() && !plan.is_empty());
    }
}

fn row_widget(row: &Row, action: &Action) -> gtk::Widget {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    line.set_margin_top(3);
    line.set_margin_bottom(3);
    line.set_margin_start(6);
    line.set_margin_end(6);
    let symbol = gtk::Label::new(Some(action.symbol()));
    symbol.set_width_chars(2);
    symbol.add_css_class("monospace");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    text.set_hexpand(true);
    let name = if row.is_directory() { format!("{}/", row.path) } else { row.path.clone() };
    let path = gtk::Label::new(Some(&name));
    path.set_xalign(0.0);
    path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let details = gtk::Label::new(Some(&format!(
        "{} · here: {} · server: {}",
        row.status.label(),
        side_text(row.local.as_ref()),
        side_text(row.remote.as_ref())
    )));
    details.set_xalign(0.0);
    details.add_css_class("dim-label");
    details.add_css_class("caption");
    details.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&path);
    text.append(&details);
    let what = gtk::Label::new(Some(&action.describe()));
    what.set_xalign(1.0);
    what.add_css_class("caption");
    if matches!(action, Action::None | Action::WithFolder(_)) {
        line.add_css_class("dim-label");
    }
    line.append(&symbol);
    line.append(&text);
    line.append(&what);
    line.upcast()
}

pub fn show(
    parent: &impl IsA<gtk::Window>,
    local_root: PathBuf,
    remote_root: String,
    session: Arc<SshSession>,
    on_run: impl Fn(SyncRun) + 'static,
) {
    let (window, content) = assistant_window(parent, "Compare & Sync Folders", 860, 640);
    let title = gtk::Label::new(Some("Compare & Sync Folders"));
    title.add_css_class("title-3");
    title.set_xalign(0.0);
    content.append(&title);
    content.append(&wrapped_label(
        &format!("This computer: `{}`\nServer: `{}`", local_root.display(), remote_root),
        &[],
    ));

    let options = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let exclude_label = gtk::Label::new(Some("Skip names"));
    exclude_label.add_css_class("dim-label");
    let exclude = gtk::Entry::new();
    exclude.set_placeholder_text(Some(".git, node_modules, *.tmp"));
    exclude.set_hexpand(true);
    let compare = gtk::Button::with_label("Compare Again");
    options.append(&exclude_label);
    options.append(&exclude);
    options.append(&compare);
    content.append(&options);

    let choices = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let direction = gtk::DropDown::from_strings(&[
        "Upload: this computer → server",
        "Download: server → this computer",
        "Both ways: the newer file wins",
    ]);
    let delete_extra = gtk::CheckButton::with_label("Also delete what the source does not have");
    delete_extra.set_tooltip_text(Some(
        "Server items go to the server trash (Undo brings them back); local items go to the Trash.",
    ));
    let show_all = gtk::CheckButton::with_label("Show identical items");
    choices.append(&direction);
    choices.append(&delete_extra);
    choices.append(&show_all);
    content.append(&choices);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    scroll.set_has_frame(true);
    content.append(&scroll);

    let status = wrapped_label("", &["dim-label"]);
    let summary = gtk::Label::new(None);
    summary.set_xalign(0.0);
    summary.set_wrap(true);
    content.append(&status);
    content.append(&summary);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let close = gtk::Button::with_label("Close");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let sync = gtk::Button::with_label("Synchronize…");
    sync.add_css_class("suggested-action");
    buttons.append(&close);
    buttons.append(&spacer);
    buttons.append(&sync);
    content.append(&buttons);
    window.set_child(Some(&content));

    let state = Rc::new(State {
        window: window.clone(),
        local_root,
        remote_root,
        session,
        exclude,
        direction,
        delete_extra,
        show_all,
        list,
        status,
        summary,
        sync: sync.clone(),
        rows: RefCell::new(Vec::new()),
        complete: Cell::new(false),
        request: Cell::new(0),
    });

    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    {
        let state = state.clone();
        compare.connect_clicked(move |_| state.compare());
    }
    {
        let weak = Rc::downgrade(&state);
        state.exclude.connect_activate(move |_| {
            if let Some(state) = weak.upgrade() {
                state.compare();
            }
        });
    }
    {
        let weak = Rc::downgrade(&state);
        state.direction.connect_selected_notify(move |_| {
            if let Some(state) = weak.upgrade() {
                state.refresh();
            }
        });
    }
    for check in [&state.delete_extra, &state.show_all] {
        let weak = Rc::downgrade(&state);
        check.connect_toggled(move |_| {
            if let Some(state) = weak.upgrade() {
                state.refresh();
            }
        });
    }
    {
        let state = state.clone();
        let on_run = Rc::new(on_run);
        sync.connect_clicked(move |_| {
            let plan = state.plan();
            if plan.is_empty() || !state.complete.get() {
                return;
            }
            let mut lines = plan.summary();
            if plan.replaced > 0 {
                lines.push("Replaced files cannot be brought back with Undo.".into());
            }
            let (weak, on_run) = (Rc::downgrade(&state), on_run.clone());
            dialogs::choose(
                &state.window,
                "Synchronize these folders?",
                &lines.join("\n"),
                &[("Cancel", ButtonStyle::Cancel), ("Synchronize", ButtonStyle::Suggested)],
                move |choice| {
                    let (Some(state), Some(_)) = (weak.upgrade(), choice) else { return };
                    let run = SyncRun {
                        local_root: state.local_root.clone(),
                        remote_root: state.remote_root.clone(),
                        session: state.session.clone(),
                        plan: state.plan(),
                        exclude: folder_sync::parse_exclude(&state.exclude.text()),
                    };
                    state.window.close();
                    on_run(run);
                },
            );
        });
    }
    window.present();
    state.compare();
}
