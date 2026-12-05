// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The transfer list under the panels (port of `TransferQueueView.swift`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{glib, pango};

use crate::ssh::Direction;
use crate::transfer_queue::{TransferQueue, TransferState, TransferTask};

struct RowWidgets {
    row: gtk::Box,
    icon: gtk::Image,
    progress: gtk::ProgressBar,
    status: gtk::Label,
    explain: gtk::Button,
    indeterminate: bool,
}

pub struct TransferView {
    pub widget: gtk::Box,
    list: gtk::Box,
    queue: Rc<TransferQueue>,
    rows: RefCell<HashMap<u64, RowWidgets>>,
    on_explain: RefCell<Option<Rc<dyn Fn(String)>>>,
}

impl TransferView {
    pub fn new(queue: Rc<TransferQueue>) -> Rc<Self> {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.add_css_class("stscp-transfers");
        widget.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.set_margin_top(6);
        header.set_margin_start(12);
        header.set_margin_end(12);
        let title = gtk::Label::new(Some("Transfers"));
        title.add_css_class("heading");
        title.set_hexpand(true);
        title.set_xalign(0.0);
        let clear = gtk::Button::with_label("Clear Finished");
        clear.add_css_class("flat");
        header.append(&title);
        header.append(&clear);
        widget.append(&header);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        list.set_margin_top(6);
        list.set_margin_bottom(8);
        list.set_margin_start(12);
        list.set_margin_end(12);
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&list)
            .min_content_height(96)
            .max_content_height(96)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        widget.append(&scrolled);
        widget.set_visible(false);

        let view = Rc::new(Self { widget, list, queue: queue.clone(), rows: RefCell::new(HashMap::new()), on_explain: RefCell::new(None) });
        {
            let queue = queue.clone();
            clear.connect_clicked(move |_| queue.clear_finished());
        }
        {
            let weak = Rc::downgrade(&view);
            queue.connect_changed(move || {
                if let Some(view) = weak.upgrade() {
                    view.refresh();
                }
            });
        }
        // Pulses the bars of transfers without a known size (folders).
        let weak = Rc::downgrade(&view);
        glib::timeout_add_local(Duration::from_millis(150), move || {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            for row in view.rows.borrow().values().filter(|r| r.indeterminate) {
                row.progress.pulse();
            }
            glib::ControlFlow::Continue
        });
        view
    }

    fn make_row(task: &TransferTask) -> RowWidgets {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let icon = gtk::Image::from_icon_name(match (task.relay_to.is_some(), task.direction) {
            (true, _) => "network-server-symbolic",
            (_, Direction::Upload) => "go-up-symbolic",
            (_, Direction::Download) => "go-down-symbolic",
        });
        let title = match (&task.relay_to, task.is_move) {
            (Some(target), _) => format!("{} → {target}", task.name),
            (None, true) => format!("Move: {}", task.name),
            (None, false) => task.name.clone(),
        };
        let name = gtk::Label::new(Some(&title));
        name.set_ellipsize(pango::EllipsizeMode::Middle);
        name.set_width_chars(28);
        name.set_max_width_chars(28);
        name.set_xalign(0.0);
        let progress = gtk::ProgressBar::new();
        progress.set_size_request(160, -1);
        progress.set_valign(gtk::Align::Center);
        let status = gtk::Label::new(None);
        status.add_css_class("dim-label");
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_ellipsize(pango::EllipsizeMode::End);
        row.append(&icon);
        row.append(&name);
        row.append(&progress);
        let explain = gtk::Button::with_label("Explain");
        explain.add_css_class("flat");
        explain.set_tooltip_text(Some("What went wrong and how to fix it"));
        explain.set_visible(false);
        row.append(&status);
        row.append(&explain);
        RowWidgets { row, icon, progress, status, explain, indeterminate: false }
    }

    /// Called with the failure message when "Explain" is pressed on a failed transfer.
    pub fn set_explain_handler(&self, handler: impl Fn(String) + 'static) {
        *self.on_explain.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn refresh(self: &Rc<Self>) {
        let tasks = self.queue.tasks();
        self.widget.set_visible(!tasks.is_empty());
        let mut rows = self.rows.borrow_mut();
        rows.retain(|id, widgets| {
            let keep = tasks.iter().any(|t| t.id == *id);
            if !keep {
                self.list.remove(&widgets.row);
            }
            keep
        });
        for task in &tasks {
            let widgets = rows.entry(task.id).or_insert_with(|| {
                let widgets = Self::make_row(task);
                let (weak, task) = (Rc::downgrade(self), task.clone());
                widgets.explain.connect_clicked(move |_| {
                    let Some(view) = weak.upgrade() else { return };
                    let handler = view.on_explain.borrow().clone();
                    if let (Some(handler), TransferState::Failed(message)) = (handler, task.state()) {
                        handler(message);
                    }
                });
                self.list.append(&widgets.row);
                widgets
            });
            let state = task.state();
            widgets.indeterminate = matches!(state, TransferState::Running(None));
            for class in ["success", "error", "accent"] {
                widgets.icon.remove_css_class(class);
            }
            let (fraction, text, class) = match &state {
                TransferState::Queued => (Some(0.0), "Queued".to_string(), "accent"),
                TransferState::Running(Some(p)) => (Some(*p), format!("{}%", (p * 100.0) as i32), "accent"),
                TransferState::Running(None) => (None, "Working…".to_string(), "accent"),
                TransferState::Completed => {
                    {
                    let mut text = if task.is_move { "Moved" } else { "Done" }.to_string();
                    for note in task.notes() {
                        text.push_str(" · ");
                        text.push_str(&note);
                    }
                    (Some(1.0), text, "success")
                }
                }
                TransferState::Failed(message) => (Some(0.0), format!("Failed: {message}"), "error"),
            };
            if let Some(fraction) = fraction {
                widgets.progress.set_fraction(fraction);
            }
            widgets.icon.add_css_class(class);
            widgets.explain.set_visible(matches!(state, TransferState::Failed(_)));
            widgets.status.set_text(&text);
            widgets.status.set_tooltip_text(Some(&text));
        }
    }
}
