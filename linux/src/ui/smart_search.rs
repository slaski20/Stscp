// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The smart search window (Ctrl+Shift+F; port of `SmartSearchView.swift`): a description of
//! the files in plain words, the `find` command the model's fields turn into, and "Run Search",
//! which hands the checked search to the main window. Nothing runs on the server before that.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::llm::Model;
use crate::smart_search::{self, SearchContext, SearchOutcome, SearchPlan};
use crate::ui::command_bar::{assistant_window, setup_view};
use crate::ui::explain::wrapped_label;

const EXAMPLES: &str = "For example: “files larger than 500 MB changed yesterday”, “PHP files changed in the last \
3 days in ~/www, without vendor”, “logs older than a month in /var/log”.";

/// `on_run` gets the accepted search and the request it came from.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    model: Result<Arc<dyn Model>, String>,
    context: SearchContext,
    open_settings: impl Fn() + 'static,
    on_run: impl Fn(SearchPlan, String) + 'static,
) {
    let (window, content) = assistant_window(parent, "Smart Search", 680, -1);
    let client = match model {
        Ok(model) => model,
        Err(hint) => {
            setup_view(
                &window,
                &content,
                &format!(
                    "Smart search turns a description such as “files larger than 500 MB changed yesterday” into a \
                     find command on the server, using Claude or a local Ollama model. {hint}"
                ),
                open_settings,
            );
            return;
        }
    };

    let heading = gtk::Label::new(Some(&format!("Search on {} in {}", context.site, context.folder)));
    heading.add_css_class("dim-label");
    heading.set_xalign(0.0);
    heading.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    content.append(&heading);
    let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("Which files are you looking for?"));
    let prepare = gtk::Button::with_label("Prepare");
    prepare.add_css_class("suggested-action");
    entry_row.append(&entry);
    entry_row.append(&prepare);
    content.append(&entry_row);
    content.append(&wrapped_label(EXAMPLES, &["dim-label", "caption"]));

    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let spinner = gtk::Spinner::new();
    let status = wrapped_label("", &[]);
    status.set_hexpand(true);
    status_row.append(&spinner);
    status_row.append(&status);
    content.append(&status_row);

    let plan_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    plan_box.set_visible(false);
    let summary = wrapped_label("", &["heading"]);
    let command = wrapped_label("", &["monospace"]);
    let frame = gtk::Frame::new(None);
    command.set_margin_top(8);
    command.set_margin_bottom(8);
    command.set_margin_start(8);
    command.set_margin_end(8);
    frame.set_child(Some(&command));
    plan_box.append(&summary);
    plan_box.append(&frame);
    plan_box.append(&wrapped_label(
        &format!(
            "Stscp runs this read-only search itself, with every value quoted, and lists each match with ls. \
             The remote panel then shows at most {} matches; .. goes back to the folder.",
            smart_search::RESULT_LIMIT
        ),
        &["dim-label", "caption"],
    ));
    content.append(&plan_box);

    content.append(&wrapped_label(
        &format!(
            "Your request and the folder paths go to {}. Nothing runs on the server until you press Run Search, \
             and the results stay in Stscp.",
            client.destination()
        ),
        &["dim-label", "caption"],
    ));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let run = gtk::Button::with_label("Run Search");
    run.add_css_class("suggested-action");
    run.set_sensitive(false);
    buttons.append(&cancel);
    buttons.append(&run);
    content.append(&buttons);
    window.set_child(Some(&content));

    let plan: Rc<RefCell<Option<(SearchPlan, String)>>> = Rc::new(RefCell::new(None));
    let run_id = Rc::new(Cell::new(0u64));

    let start = {
        let (entry, prepare, spinner, status, plan_box, summary, command, run, plan, run_id) = (
            entry.clone(),
            prepare.clone(),
            spinner.clone(),
            status.clone(),
            plan_box.clone(),
            summary.clone(),
            command.clone(),
            run.clone(),
            plan.clone(),
            run_id.clone(),
        );
        Rc::new(move || {
            let request = entry.text().trim().to_string();
            if request.is_empty() {
                return;
            }
            let id = run_id.get() + 1;
            run_id.set(id);
            plan.borrow_mut().take();
            run.set_sensitive(false);
            plan_box.set_visible(false);
            status.remove_css_class("error");
            status.set_text(&format!("Asking {}…", client.name()));
            spinner.start();
            prepare.set_sensitive(false);
            let (client, context) = (client.clone(), context.clone());
            let (entry, prepare, spinner, status, plan_box, summary, command, run, plan, run_id) = (
                entry.clone(),
                prepare.clone(),
                spinner.clone(),
                status.clone(),
                plan_box.clone(),
                summary.clone(),
                command.clone(),
                run.clone(),
                plan.clone(),
                run_id.clone(),
            );
            glib::spawn_future_local(async move {
                let outcome = smart_search::prepare(client, context, &request).await;
                if run_id.get() != id {
                    return;
                }
                spinner.stop();
                prepare.set_sensitive(true);
                match outcome {
                    Ok(SearchOutcome::Plan(_)) if entry.text().trim() != request => {
                        status.set_text("The request changed meanwhile; press Prepare again.");
                    }
                    Ok(SearchOutcome::Plan(found)) => {
                        status.set_text("Check the command, then press Run Search.");
                        summary.set_text(&found.summary);
                        summary.set_visible(!found.summary.is_empty());
                        command.set_text(&found.command());
                        plan_box.set_visible(true);
                        *plan.borrow_mut() = Some((found, request));
                        run.set_sensitive(true);
                        run.grab_focus();
                    }
                    Ok(SearchOutcome::Message(text)) => status.set_text(&text),
                    Err(error) => {
                        status.add_css_class("error");
                        status.set_text(&error);
                    }
                }
            });
        })
    };
    {
        let start = start.clone();
        entry.connect_activate(move |_| start());
    }
    prepare.connect_clicked(move |_| start());
    // A changed request needs a new command before anything runs.
    {
        let (plan, run, plan_box) = (plan.clone(), run.clone(), plan_box.clone());
        entry.connect_changed(move |_| {
            if plan.borrow_mut().take().is_some() {
                run.set_sensitive(false);
                plan_box.set_visible(false);
            }
        });
    }
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (window, plan) = (window.clone(), plan.clone());
        let on_run = Rc::new(on_run);
        run.connect_clicked(move |_| {
            let Some((found, request)) = plan.borrow_mut().take() else { return };
            window.close();
            on_run(found, request);
        });
    }
    {
        let run_id = run_id.clone();
        window.connect_close_request(move |_| {
            run_id.set(run_id.get() + 1);
            glib::Propagation::Proceed
        });
    }
    window.present();
    entry.grab_focus();
}
