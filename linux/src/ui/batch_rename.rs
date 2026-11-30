// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The batch rename window (Shift+F2; port of `BatchRenameView.swift`): a template, an optional
//! find/replace and a case change, with every old and new name shown before anything changes.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::background::blocking;
use crate::batch_rename::{self, CaseChange, PreviewRow, RenameRule};
use crate::llm::{Model, ToolAnswer};
use crate::ui::command_bar::assistant_window;
use crate::ui::explain::wrapped_label;

/// At most this many rows are listed; all of them are renamed.
const SHOWN_ROWS: usize = 500;

struct Form {
    template: gtk::Entry,
    start: gtk::SpinButton,
    step: gtk::SpinButton,
    find: gtk::Entry,
    replace: gtk::Entry,
    regex: gtk::CheckButton,
    ignore_case: gtk::CheckButton,
    case: gtk::DropDown,
    list: gtk::ListBox,
    summary: gtk::Label,
    rename: gtk::Button,
    paths: Vec<String>,
    taken: HashMap<String, HashSet<String>>,
    /// Names proposed by the assistant, until cleared.
    suggested: RefCell<HashMap<String, String>>,
}

/// The assistant for Suggest Names; `excluded` tells which paths are on the AI exclusion list.
pub struct Assistant {
    pub model: Result<Arc<dyn Model>, String>,
    pub excluded: Box<dyn Fn(&str) -> bool>,
}

impl Form {
    fn rule(&self) -> RenameRule {
        RenameRule {
            template: self.template.text().to_string(),
            find: self.find.text().to_string(),
            replace: self.replace.text().to_string(),
            regex: self.regex.is_active(),
            ignore_case: self.ignore_case.is_active(),
            case: match self.case.selected() {
                1 => CaseChange::Lower,
                2 => CaseChange::Upper,
                _ => CaseChange::Keep,
            },
            counter_start: self.start.value_as_int().max(0) as u64,
            counter_step: self.step.value_as_int().max(1) as u64,
            suggested: self.suggested.borrow().clone(),
        }
    }

    fn preview(&self) -> Result<Vec<PreviewRow>, String> {
        batch_rename::preview(&self.paths, &self.rule(), &self.taken)
    }

    fn refresh(&self) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let rows = match self.preview() {
            Ok(rows) => rows,
            Err(error) => {
                self.summary.set_text(&error);
                self.rename.set_sensitive(false);
                return;
            }
        };
        for row in rows.iter().take(SHOWN_ROWS) {
            self.list.append(&row_widget(row));
        }
        if rows.len() > SHOWN_ROWS {
            let more = gtk::Label::new(Some(&format!("…and {} more", rows.len() - SHOWN_ROWS)));
            more.add_css_class("dim-label");
            self.list.append(&more);
        }
        let renamed = rows.iter().filter(|r| r.will_rename()).count();
        let problems = rows.iter().filter(|r| r.problem.is_some()).count();
        let unchanged = rows.len() - renamed - problems;
        let mut parts = vec![format!("{renamed} of {} will be renamed", rows.len())];
        if unchanged > 0 {
            parts.push(format!("{unchanged} unchanged"));
        }
        if problems > 0 {
            parts.push(format!("{problems} skipped because of a problem"));
        }
        self.summary.set_text(&format!("{}.", parts.join(", ")));
        self.rename.set_label(&if renamed == 1 { "Rename 1 Item".to_string() } else { format!("Rename {renamed} Items") });
        self.rename.set_sensitive(renamed > 0);
    }
}

fn row_widget(row: &PreviewRow) -> gtk::Widget {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    line.set_margin_top(3);
    line.set_margin_bottom(3);
    line.set_margin_start(6);
    line.set_margin_end(6);
    let old = gtk::Label::new(Some(&row.old_name));
    old.set_xalign(0.0);
    old.set_hexpand(true);
    old.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let arrow = gtk::Label::new(Some("→"));
    let new = gtk::Label::new(Some(&match &row.problem {
        Some(problem) => format!("{}  ({problem})", row.new_name),
        None if row.new_name == row.old_name => "unchanged".to_string(),
        None => row.new_name.clone(),
    }));
    new.set_xalign(0.0);
    new.set_hexpand(true);
    new.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    if row.problem.is_some() {
        new.add_css_class("error");
    } else if !row.will_rename() {
        new.add_css_class("dim-label");
    }
    line.append(&old);
    line.append(&arrow);
    line.append(&new);
    line.upcast()
}

fn labeled(grid: &gtk::Grid, row: i32, title: &str, widget: &impl IsA<gtk::Widget>) {
    let label = gtk::Label::new(Some(title));
    label.set_xalign(1.0);
    label.add_css_class("dim-label");
    grid.attach(&label, 0, row, 1, 1);
    widget.set_hexpand(true);
    grid.attach(widget, 1, row, 1, 1);
}

/// `paths` are the selected items in panel order; `taken` the other names in their folders.
/// `on_rename` gets the preview rows when the user confirms.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    place: &str,
    paths: Vec<String>,
    taken: HashMap<String, HashSet<String>>,
    assistant: Assistant,
    on_rename: impl Fn(Vec<PreviewRow>) + 'static,
) {
    let (window, content) = assistant_window(parent, "Rename Items", 720, 600);
    let title = gtk::Label::new(Some(&format!("Rename {} items {place}", paths.len())));
    title.add_css_class("title-3");
    title.set_xalign(0.0);
    content.append(&title);

    let grid = gtk::Grid::builder().row_spacing(6).column_spacing(12).build();
    let template = gtk::Entry::new();
    template.set_text("[N][E]");
    labeled(&grid, 0, "New name", &template);
    let fields = wrapped_label(
        "`[N]` name, `[E]` extension with its dot, `[P]` folder name, `[C]` counter, `[C:3]` counter with 3 digits.",
        &["dim-label", "caption"],
    );
    grid.attach(&fields, 1, 1, 1, 1);
    let counter = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let start = gtk::SpinButton::with_range(0.0, 1_000_000.0, 1.0);
    start.set_value(1.0);
    let step = gtk::SpinButton::with_range(1.0, 1000.0, 1.0);
    let step_label = gtk::Label::new(Some("step"));
    step_label.add_css_class("dim-label");
    counter.append(&start);
    counter.append(&step_label);
    counter.append(&step);
    labeled(&grid, 2, "Counter from", &counter);
    let find = gtk::Entry::new();
    find.set_placeholder_text(Some("Text or regular expression (optional)"));
    labeled(&grid, 3, "Find", &find);
    let replace = gtk::Entry::new();
    replace.set_placeholder_text(Some("Replacement; $1 inserts the first group of a regular expression"));
    labeled(&grid, 4, "Replace with", &replace);
    let flags = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let regex = gtk::CheckButton::with_label("Regular expression");
    let ignore_case = gtk::CheckButton::with_label("Ignore case");
    let case = gtk::DropDown::from_strings(&["Keep case", "lowercase", "UPPERCASE"]);
    flags.append(&regex);
    flags.append(&ignore_case);
    flags.append(&case);
    grid.attach(&flags, 1, 5, 1, 1);
    let ai_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let describe = gtk::Entry::new();
    describe.set_hexpand(true);
    describe.set_placeholder_text(Some("Describe the names, e.g. “date first, then the place” (optional)"));
    let suggest = gtk::Button::with_label("Suggest Names");
    let clear = gtk::Button::with_label("Clear Suggestions");
    clear.set_visible(false);
    let spinner = gtk::Spinner::new();
    ai_row.append(&describe);
    ai_row.append(&suggest);
    ai_row.append(&clear);
    ai_row.append(&spinner);
    labeled(&grid, 6, "Assistant", &ai_row);
    let ai_note = wrapped_label("", &["dim-label", "caption"]);
    grid.attach(&ai_note, 1, 7, 1, 1);
    content.append(&grid);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    scroll.set_has_frame(true);
    content.append(&scroll);
    let summary = gtk::Label::new(None);
    summary.set_xalign(0.0);
    summary.set_wrap(true);
    content.append(&summary);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let rename = gtk::Button::with_label("Rename");
    rename.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&rename);
    content.append(&buttons);
    window.set_child(Some(&content));

    let form = Rc::new(Form {
        template,
        start,
        step,
        find,
        replace,
        regex,
        ignore_case,
        case,
        list,
        summary,
        rename: rename.clone(),
        paths,
        taken,
        suggested: RefCell::default(),
    });
    match &assistant.model {
        Ok(model) => ai_note.set_text(&format!(
            "Suggest Names sends only the names of the selected items and your description to {}; files on the AI \
             exclusion list are left out. The suggestions replace the template; every name is shown above before \
             anything is renamed.",
            model.destination()
        )),
        Err(hint) => {
            suggest.set_sensitive(false);
            ai_note.set_text(&format!("Suggest Names uses the assistant. {hint}"));
        }
    }
    if let Ok(model) = assistant.model {
        let (form_c, describe_c, spinner_c, clear_c, note_c) = (form.clone(), describe.clone(), spinner.clone(), clear.clone(), ai_note.clone());
        let excluded = assistant.excluded;
        let running = Rc::new(Cell::new(false));
        let on_suggest = Rc::new(move || {
            let (form, describe, spinner, clear, ai_note) = (&form_c, &describe_c, &spinner_c, &clear_c, &note_c);
            if running.get() {
                return;
            }
            let sent: Vec<String> = form.paths.iter().filter(|p| !excluded(p)).take(batch_rename::SUGGEST_LIMIT).cloned().collect();
            if sent.is_empty() {
                ai_note.set_text("All selected items are on the AI exclusion list, so nothing was sent.");
                return;
            }
            let left_out = form.paths.len() - sent.len();
            running.set(true);
            spinner.start();
            ai_note.remove_css_class("error");
            ai_note.set_text(&format!("Asking {}…", model.name()));
            let (worker, request, language) = (model.clone(), describe.text().to_string(), crate::claude::user_language());
            let (form, spinner, clear, ai_note, running) = (form.clone(), spinner.clone(), clear.clone(), ai_note.clone(), running.clone());
            let name = model.name();
            glib::spawn_future_local(async move {
                let result = blocking(move || batch_rename::suggest(worker.as_ref(), &request, &sent, &language)).await;
                running.set(false);
                spinner.stop();
                match result {
                    Ok(ToolAnswer::Value(names)) => {
                        let count = names.len();
                        *form.suggested.borrow_mut() = names;
                        clear.set_visible(count > 0);
                        let skipped = if left_out > 0 { format!(" {left_out} items were not sent (AI exclusion list).") } else { String::new() };
                        ai_note.set_text(&format!("{name} suggested {count} new names; check them below.{skipped}"));
                        form.refresh();
                    }
                    Ok(ToolAnswer::Message(text)) => ai_note.set_text(&text),
                    Err(error) => {
                        ai_note.add_css_class("error");
                        ai_note.set_text(&error);
                    }
                }
            });
        });
        {
            let on_suggest = on_suggest.clone();
            suggest.connect_clicked(move |_| on_suggest());
        }
        describe.connect_activate(move |_| on_suggest());
        let (form, clear_note) = (form.clone(), ai_note.clone());
        clear.connect_clicked(move |button| {
            form.suggested.borrow_mut().clear();
            button.set_visible(false);
            clear_note.set_text("Suggestions cleared; the template applies again.");
            form.refresh();
        });
    }
    for entry in [&form.template, &form.find, &form.replace] {
        let weak = Rc::downgrade(&form);
        entry.connect_changed(move |_| {
            if let Some(form) = weak.upgrade() {
                form.refresh();
            }
        });
    }
    for spin in [&form.start, &form.step] {
        let weak = Rc::downgrade(&form);
        spin.connect_value_changed(move |_| {
            if let Some(form) = weak.upgrade() {
                form.refresh();
            }
        });
    }
    for check in [&form.regex, &form.ignore_case] {
        let weak = Rc::downgrade(&form);
        check.connect_toggled(move |_| {
            if let Some(form) = weak.upgrade() {
                form.refresh();
            }
        });
    }
    {
        let weak = Rc::downgrade(&form);
        form.case.connect_selected_notify(move |_| {
            if let Some(form) = weak.upgrade() {
                form.refresh();
            }
        });
    }
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (form, window) = (form.clone(), window.clone());
        rename.connect_clicked(move |_| {
            let Ok(rows) = form.preview() else { return };
            if !rows.iter().any(PreviewRow::will_rename) {
                return;
            }
            window.close();
            on_rename(rows);
        });
    }
    form.refresh();
    window.present();
    form.template.grab_focus();
    form.template.select_region(0, 3);
}
