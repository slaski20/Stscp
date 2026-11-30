// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The server cleanup windows (port of `CleanupView.swift`): "What Takes Space?" and
//! "Duplicates and Junk". Scan runs fixed, read-only commands and shows the result without the
//! model; Ask for a Plan sends that result (minus the AI exclusion list) and shows the proposed
//! items with a checkbox each; only Move to Server Trash changes anything, after a question,
//! and Undo brings the items back.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::ai_exclusions::AiExclusions;
use crate::background::blocking;
use crate::claude;
use crate::cleanup::{self, human, Candidate, CleanupPlan, Mode};
use crate::llm::{Model, ToolAnswer};
use crate::remote_path;
use crate::ssh::SshSession;
use crate::ui::command_bar::assistant_window;
use crate::ui::dialogs::{self, ButtonStyle};
use crate::ui::explain::{markup_with_code, wrapped_label};
use crate::{disk_usage, duplicates};

pub struct CleanupContext {
    pub folder: String,
    pub home: Option<String>,
    pub utc_offset_minutes: i32,
    pub exclusions: AiExclusions,
}

/// The scan's text for the model and the candidates it may propose.
#[derive(Default)]
struct Report {
    text: String,
    candidates: Vec<Candidate>,
}

fn space_overview(usage: &disk_usage::DiskUsage) -> String {
    let mut lines = Vec::new();
    if let Some(fs) = &usage.filesystem {
        lines.push(format!(
            "Disk {} ({}): {} of {} used, {} free.",
            fs.mount,
            fs.device,
            human(fs.used),
            human(fs.size),
            human(fs.available)
        ));
    }
    if let Some(total) = usage.total {
        lines.push(format!("{} takes {}.", usage.folder, human(total)));
    }
    for (path, size) in usage.folders.iter().take(10) {
        lines.push(format!("  {}   `{path}`", human(*size)));
    }
    let candidates: u64 = usage.candidates.iter().filter(|c| !c.is_directory).map(|c| c.size).sum();
    lines.push(format!(
        "Found {} cleanup candidates (old logs, dumps, caches, temporary and very large files), {} in files.",
        usage.candidates.len(),
        human(candidates)
    ));
    lines.join("\n")
}

fn duplicates_overview(scan: &duplicates::Scan) -> String {
    let mut lines = vec![format!(
        "{} groups of identical files ({} in extra copies), {} empty folders, {} temporary files.",
        scan.groups.len(),
        human(scan.wasted()),
        scan.empty_folders.len(),
        scan.temporary.len()
    )];
    for group in scan.groups.iter().take(5) {
        let names: Vec<String> = group.iter().take(3).map(|f| format!("`{}`", f.path)).collect();
        let more = if group.len() > 3 { format!(" and {} more", group.len() - 3) } else { String::new() };
        lines.push(format!("  {} × {}: {}{more}", group.len(), human(group[0].size), names.join(", ")));
    }
    if scan.truncated {
        lines.push(format!("Only the first {} files were compared.", duplicates::FILE_LIMIT));
    }
    lines.join("\n")
}

fn plan_row(item: &cleanup::PlanItem) -> (gtk::Widget, gtk::CheckButton) {
    let check = gtk::CheckButton::new();
    check.set_active(true);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let path = gtk::Label::new(Some(&item.candidate.path));
    path.set_xalign(0.0);
    path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    path.set_selectable(true);
    let size = if item.candidate.category == cleanup::Category::EmptyFolder { "empty".to_string() } else { human(item.candidate.size) };
    let detail = gtk::Label::new(Some(&format!("{size} · {} · {}", item.candidate.category.label(), item.reason)));
    detail.set_xalign(0.0);
    detail.set_wrap(true);
    detail.add_css_class("dim-label");
    detail.add_css_class("caption");
    text.append(&path);
    text.append(&detail);
    text.set_hexpand(true);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_margin_top(4);
    row.set_margin_bottom(4);
    row.set_margin_start(6);
    row.set_margin_end(6);
    row.append(&check);
    row.append(&text);
    (row.upcast(), check)
}

/// `on_trash` gets the approved paths and the operation-log title.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    mode: Mode,
    model: Result<Arc<dyn Model>, String>,
    session: Arc<SshSession>,
    context: CleanupContext,
    on_trash: impl Fn(Vec<String>, String) + 'static,
) {
    let title = match mode {
        Mode::Space => "What Takes Space?",
        Mode::Duplicates => "Duplicates and Junk",
    };
    let (window, content) = assistant_window(parent, title, 760, 640);
    let intro = match mode {
        Mode::Space => "Scan measures the folder and its subfolders on the server (`du`, `df`) and looks for old logs, \
                        crash dumps, caches, temporary files and files over 100 MB (`find`). It reads names and sizes only.",
        Mode::Duplicates => "Scan lists the files in the folder (`find`) and compares files of the same size by their \
                             SHA-256 sums, computed on the server; it also finds empty folders and temporary files. \
                             Files under 1 KB and .git folders are left out.",
    };
    content.append(&wrapped_label(intro, &["dim-label"]));
    let folder_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let folder = gtk::Entry::new();
    folder.set_text(&context.folder);
    folder.set_hexpand(true);
    let scan = gtk::Button::with_label("Scan");
    scan.add_css_class("suggested-action");
    let spinner = gtk::Spinner::new();
    folder_row.append(&folder);
    folder_row.append(&scan);
    folder_row.append(&spinner);
    content.append(&folder_row);
    let overview = wrapped_label("", &[]);
    overview.set_selectable(true);
    overview.set_visible(false);
    content.append(&overview);

    let ask_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let question = gtk::Entry::new();
    question.set_hexpand(true);
    question.set_placeholder_text(Some(match mode {
        Mode::Space => "Optional, e.g. “what can I safely delete?” or “keep the backups”",
        Mode::Duplicates => "Optional, e.g. “keep the copies in Photos”",
    }));
    let ask = gtk::Button::with_label("Ask for a Plan");
    ask.set_sensitive(false);
    ask_row.append(&question);
    ask_row.append(&ask);
    content.append(&ask_row);
    let status = wrapped_label("", &["dim-label", "caption"]);
    content.append(&status);
    match &model {
        Ok(model) => status.set_text(&format!(
            "Ask for a Plan sends the scan result (paths, sizes, dates; items on the AI exclusion list are left out) to \
             {}. Nothing is deleted without your approval; approved items go to the server trash, and Undo restores them.",
            model.destination()
        )),
        Err(hint) => status.set_text(&format!("The scan works without the assistant. For a plan: {hint}")),
    }

    let summary = wrapped_label("", &[]);
    summary.set_selectable(true);
    summary.set_visible(false);
    content.append(&summary);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    scroll.set_has_frame(true);
    content.append(&scroll);

    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let total = gtk::Label::new(None);
    total.set_hexpand(true);
    total.set_xalign(0.0);
    let close = gtk::Button::with_label("Close");
    let trash = gtk::Button::with_label("Move to Server Trash…");
    trash.add_css_class("destructive-action");
    trash.set_sensitive(false);
    bottom.append(&total);
    bottom.append(&close);
    bottom.append(&trash);
    content.append(&bottom);
    window.set_child(Some(&content));

    let report = Rc::new(RefCell::new(Report::default()));
    let rows: Rc<RefCell<Vec<(cleanup::PlanItem, gtk::CheckButton)>>> = Rc::default();
    let context = Rc::new(context);
    let generation = Rc::new(std::cell::Cell::new(0u64));
    let model = model.ok();
    let update_total = {
        let (rows, total, trash) = (rows.clone(), total.clone(), trash.clone());
        Rc::new(move || {
            let rows = rows.borrow();
            let chosen: Vec<&cleanup::PlanItem> = rows.iter().filter(|(_, c)| c.is_active()).map(|(i, _)| i).collect();
            let bytes: u64 = chosen.iter().map(|i| i.candidate.size).sum();
            total.set_text(&if rows.is_empty() {
                String::new()
            } else {
                format!("{} of {} items chosen, {}", chosen.len(), rows.len(), human(bytes))
            });
            trash.set_sensitive(!chosen.is_empty());
        })
    };
    let clear_plan = {
        let (rows, list, summary, update_total) = (rows.clone(), list.clone(), summary.clone(), update_total.clone());
        move || {
            rows.borrow_mut().clear();
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            summary.set_visible(false);
            update_total();
        }
    };

    {
        let (folder, spinner, overview, ask, report, context, generation, session) =
            (folder.clone(), spinner.clone(), overview.clone(), ask.clone(), report.clone(), context.clone(), generation.clone(), session.clone());
        let has_model = model.is_some();
        let clear_plan = clear_plan.clone();
        scan.connect_clicked(move |button| {
            let path = folder.text().trim().to_string();
            let home = context.home.clone().unwrap_or_else(|| "/".into());
            let path = match path.as_str() {
                "~" => home,
                _ if path.starts_with("~/") => remote_path::join(&home, &path[2..]),
                _ => path,
            };
            if !path.starts_with('/') {
                overview.set_visible(true);
                overview.set_text("Enter an absolute folder on the server.");
                return;
            }
            let id = generation.get() + 1;
            generation.set(id);
            clear_plan();
            button.set_sensitive(false);
            ask.set_sensitive(false);
            spinner.start();
            overview.set_visible(true);
            overview.remove_css_class("error");
            overview.set_text("Scanning… (large folders take a while)");
            let (button, spinner, overview, ask, report, context, generation, session) =
                (button.clone(), spinner.clone(), overview.clone(), ask.clone(), report.clone(), context.clone(), generation.clone(), session.clone());
            glib::spawn_future_local(async move {
                let worker = path.clone();
                let result: Result<(String, Report), String> = match mode {
                    Mode::Space => blocking(move || session.disk_usage(&worker)).await.map_err(|e| e.to_string()).map(|usage| {
                        let (text, candidates, _) =
                            disk_usage::report(&usage, &context.exclusions, context.home.as_deref(), context.utc_offset_minutes);
                        (space_overview(&usage), Report { text, candidates })
                    }),
                    Mode::Duplicates => {
                        blocking(move || session.scan_duplicates(&worker)).await.map_err(|e| e.to_string()).map(|scan| {
                            let (text, candidates, _) =
                                duplicates::report(&scan, &context.exclusions, context.home.as_deref(), context.utc_offset_minutes);
                            (duplicates_overview(&scan), Report { text, candidates })
                        })
                    }
                };
                if generation.get() != id {
                    return;
                }
                spinner.stop();
                button.set_sensitive(true);
                match result {
                    Ok((text, scanned)) => {
                        overview.set_markup(&markup_with_code(&text));
                        ask.set_sensitive(has_model && !scanned.candidates.is_empty());
                        if scanned.candidates.is_empty() {
                            overview.set_markup(&markup_with_code(&format!("{text}\nNothing to propose.")));
                        }
                        *report.borrow_mut() = scanned;
                    }
                    Err(error) => {
                        overview.add_css_class("error");
                        overview.set_text(&error);
                    }
                }
            });
        });
    }
    if let Some(model) = model {
        let (question, spinner, summary, list, rows, report, generation, update_total, status) =
            (question.clone(), spinner.clone(), summary.clone(), list.clone(), rows.clone(), report.clone(), generation.clone(), update_total.clone(), status.clone());
        let clear_plan = clear_plan.clone();
        ask.connect_clicked(move |button| {
            let id = generation.get() + 1;
            generation.set(id);
            clear_plan();
            button.set_sensitive(false);
            spinner.start();
            summary.set_visible(true);
            summary.remove_css_class("error");
            summary.set_text(&format!("Asking {}…", model.name()));
            let (text, candidates) = {
                let report = report.borrow();
                (report.text.clone(), report.candidates.clone())
            };
            let (request, language, worker) = (question.text().to_string(), claude::user_language(), model.clone());
            let (button, spinner, summary, list, rows, generation, update_total, status) =
                (button.clone(), spinner.clone(), summary.clone(), list.clone(), rows.clone(), generation.clone(), update_total.clone(), status.clone());
            let destination = model.destination();
            glib::spawn_future_local(async move {
                let answer = blocking(move || cleanup::propose(worker.as_ref(), mode, &text, &candidates, &request, &language)).await;
                if generation.get() != id {
                    return;
                }
                spinner.stop();
                button.set_sensitive(true);
                status.set_text(&format!("Sent the scan result to {destination}. Check every item before you move it."));
                match answer {
                    Ok(ToolAnswer::Value(CleanupPlan { summary: text, items })) => {
                        summary.set_markup(&markup_with_code(if items.is_empty() {
                            if text.is_empty() { "Nothing to clean up." } else { &text }
                        } else {
                            &text
                        }));
                        for item in items {
                            let (widget, check) = plan_row(&item);
                            let update_total = update_total.clone();
                            check.connect_toggled(move |_| update_total());
                            list.append(&widget);
                            rows.borrow_mut().push((item, check));
                        }
                        update_total();
                    }
                    Ok(ToolAnswer::Message(text)) => summary.set_markup(&markup_with_code(&text)),
                    Err(error) => {
                        summary.add_css_class("error");
                        summary.set_text(&error);
                    }
                }
            });
        });
    }
    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    {
        let (rows, window) = (rows.clone(), window.clone());
        let on_trash = Rc::new(on_trash);
        trash.connect_clicked(move |_| {
            let chosen: Vec<cleanup::PlanItem> =
                rows.borrow().iter().filter(|(_, c)| c.is_active()).map(|(i, _)| i.clone()).collect();
            if chosen.is_empty() {
                return;
            }
            let bytes: u64 = chosen.iter().map(|i| i.candidate.size).sum();
            let message = format!(
                "{} items ({}) go to the server trash (~/.stscp-trash); Undo brings them back. The disk space is freed \
                 only after Empty Server Trash.",
                chosen.len(),
                human(bytes)
            );
            let (window, on_trash) = (window.clone(), on_trash.clone());
            dialogs::choose(
                &window.clone(),
                "Move the chosen items to the server trash?",
                &message,
                &[("Cancel", ButtonStyle::Cancel), ("Move to Server Trash", ButtonStyle::Destructive)],
                move |choice| {
                    if choice.is_none() {
                        return;
                    }
                    let paths: Vec<String> = chosen.iter().map(|i| i.candidate.path.clone()).collect();
                    let title = match mode {
                        Mode::Space => format!("Clean up {} items", paths.len()),
                        Mode::Duplicates => format!("Remove {} duplicates and junk items", paths.len()),
                    };
                    window.close();
                    on_trash(paths, title);
                },
            );
        });
    }
    {
        let generation = generation.clone();
        window.connect_close_request(move |_| {
            generation.set(generation.get() + 1);
            glib::Propagation::Proceed
        });
    }
    window.present();
    scan.grab_focus();
}
