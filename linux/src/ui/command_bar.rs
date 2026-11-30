// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The command bar window (Ctrl+K; port of `CommandBarView.swift`): a request in plain words,
//! Claude's progress while it looks around, then the plan with a checkbox per action. Only
//! "Run" hands the checked actions to the main window, which executes them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::llm::Model;
use crate::command_agent::{self, ActionKind, AgentContext, Outcome, PlanItem, Workspace};
use crate::ui::explain::wrapped_label;

const EXAMPLES: &str = "For example: “download the nginx logs from the last 3 days from /var/log/nginx to Downloads”, \
“delete .tmp files older than a week in this folder”, “upload this folder to the server without node_modules and .git”.";

fn icon_for(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::Download => "go-down-symbolic",
        ActionKind::Upload => "go-up-symbolic",
        ActionKind::DeleteRemote | ActionKind::DeleteLocal => "user-trash-symbolic",
    }
}

/// A modal window for an assistant feature that Escape closes, and its padded content box.
/// The caller sets the content as the child and presents the window.
pub fn assistant_window(parent: &impl IsA<gtk::Window>, title: &str, width: i32, height: i32) -> (gtk::Window, gtk::Box) {
    let window = gtk::Window::builder()
        .title(title)
        .modal(true)
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(width)
        .default_height(height)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);
    (window, content)
}

/// Fills `window` with what the feature does and how to set up a model, and presents it.
pub fn setup_view(window: &gtk::Window, content: &gtk::Box, explanation: &str, open_settings: impl Fn() + 'static) {
    let title = gtk::Label::new(Some("Set up the assistant first"));
    title.add_css_class("title-3");
    title.set_xalign(0.0);
    content.append(&title);
    content.append(&wrapped_label(explanation, &[]));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    let close = gtk::Button::with_label("Close");
    let settings = gtk::Button::with_label("Open Settings");
    settings.add_css_class("suggested-action");
    row.append(&close);
    row.append(&settings);
    content.append(&row);
    window.set_child(Some(content));
    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    {
        let window = window.clone();
        settings.connect_clicked(move |_| {
            window.close();
            open_settings();
        });
    }
    window.present();
}

struct State {
    run_id: Cell<u64>,
    cancelled: RefCell<Rc<Cell<bool>>>,
    items: RefCell<Vec<(PlanItem, gtk::CheckButton)>>,
}

/// `model` is the assistant chosen in Settings, or what to set up; `open_settings` is offered
/// then. `on_run` gets the checked actions.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    model: Result<Arc<dyn Model>, String>,
    context: AgentContext,
    workspace: Arc<dyn Workspace>,
    open_settings: impl Fn() + 'static,
    on_run: impl Fn(Vec<PlanItem>) + 'static,
) {
    let (window, content) = assistant_window(parent, "Command", 720, 520);
    let client = match model {
        Ok(model) => model,
        Err(hint) => {
            setup_view(
                &window,
                &content,
                &format!(
                    "The command bar turns a request in your own words into a plan of transfers and deletions, using \
                     Claude or a local Ollama model. {hint}"
                ),
                open_settings,
            );
            return;
        }
    };

    let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("What should Stscp do?"));
    let plan_button = gtk::Button::with_label("Plan");
    plan_button.add_css_class("suggested-action");
    entry_row.append(&entry);
    entry_row.append(&plan_button);
    content.append(&entry_row);
    content.append(&wrapped_label(EXAMPLES, &["dim-label", "caption"]));

    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let spinner = gtk::Spinner::new();
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_hexpand(true);
    status.set_wrap(true);
    status_row.append(&spinner);
    status_row.append(&status);
    content.append(&status_row);

    let summary = wrapped_label("", &["heading"]);
    summary.set_visible(false);
    content.append(&summary);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    content.append(&scrolled);

    content.append(&wrapped_label(
        &format!(
            "Until you press Run, {} only lists and searches folders. Your request and the file names it looks at go to {}.",
            client.name(),
            client.destination()
        ),
        &["dim-label", "caption"],
    ));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let run = gtk::Button::with_label("Run");
    run.set_sensitive(false);
    buttons.append(&cancel);
    buttons.append(&run);
    content.append(&buttons);
    window.set_child(Some(&content));

    let state = Rc::new(State {
        run_id: Cell::new(0),
        cancelled: RefCell::new(Rc::new(Cell::new(false))),
        items: RefCell::new(Vec::new()),
    });

    // The Run button names how many actions run, and turns red when something is deleted.
    let update_run = {
        let (state, run) = (state.clone(), run.clone());
        Rc::new(move || {
            let items = state.items.borrow();
            let checked: Vec<&PlanItem> = items.iter().filter(|(_, c)| c.is_active()).map(|(i, _)| i).collect();
            run.set_sensitive(!checked.is_empty());
            run.set_label(&match checked.len() {
                0 => "Run".to_string(),
                1 => "Run 1 Action".to_string(),
                n => format!("Run {n} Actions"),
            });
            let deletes = checked.iter().any(|i| matches!(i.kind, ActionKind::DeleteRemote | ActionKind::DeleteLocal));
            run.remove_css_class("suggested-action");
            run.remove_css_class("destructive-action");
            run.add_css_class(if deletes { "destructive-action" } else { "suggested-action" });
        })
    };

    let show_plan = {
        let (state, list, summary, update_run) = (state.clone(), list.clone(), summary.clone(), update_run.clone());
        move |plan: command_agent::Plan| {
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            summary.set_markup(&glib::markup_escape_text(&plan.summary));
            summary.set_visible(!plan.summary.is_empty());
            let mut rows = Vec::new();
            for item in plan.items {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let check = gtk::CheckButton::new();
                check.set_active(item.problem.is_none());
                check.set_sensitive(item.problem.is_none());
                check.set_valign(gtk::Align::Start);
                let icon = gtk::Image::from_icon_name(icon_for(item.kind));
                icon.set_valign(gtk::Align::Start);
                let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
                text.set_hexpand(true);
                let title = wrapped_label(&item.title(), &[]);
                text.append(&title);
                text.append(&wrapped_label(&item.detail(), &["dim-label", "caption"]));
                if let Some(problem) = &item.problem {
                    text.append(&wrapped_label(problem, &["error", "caption"]));
                }
                row.append(&check);
                row.append(&icon);
                row.append(&text);
                list.append(&row);
                let update = update_run.clone();
                check.connect_toggled(move |_| update());
                rows.push((item, check));
            }
            if rows.is_empty() {
                list.append(&wrapped_label("The plan has no actions.", &["dim-label"]));
            }
            *state.items.borrow_mut() = rows;
            update_run();
        }
    };
    let show_plan = Rc::new(show_plan);

    let start = {
        let (state, entry, plan_button, spinner, status, list, summary, update_run) = (
            state.clone(),
            entry.clone(),
            plan_button.clone(),
            spinner.clone(),
            status.clone(),
            list.clone(),
            summary.clone(),
            update_run.clone(),
        );
        move || {
            let request = entry.text().trim().to_string();
            if request.is_empty() {
                return;
            }
            // A new request supersedes one still running.
            state.cancelled.borrow().set(true);
            let cancelled = Rc::new(Cell::new(false));
            *state.cancelled.borrow_mut() = cancelled.clone();
            let id = state.run_id.get() + 1;
            state.run_id.set(id);
            state.items.borrow_mut().clear();
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            summary.set_visible(false);
            update_run();
            status.remove_css_class("error");
            spinner.start();
            plan_button.set_sensitive(false);
            let (client, workspace, context) = (client.clone(), workspace.clone(), context.clone());
            let (state, plan_button, spinner, status, show_plan) =
                (state.clone(), plan_button.clone(), spinner.clone(), status.clone(), show_plan.clone());
            glib::spawn_future_local(async move {
                let progress = {
                    let (status, state) = (status.clone(), state.clone());
                    move |text: String| {
                        if state.run_id.get() == id {
                            status.set_text(&text);
                        }
                    }
                };
                let outcome = command_agent::plan(client, workspace, context, &request, progress, &cancelled).await;
                if cancelled.get() || state.run_id.get() != id {
                    return;
                }
                spinner.stop();
                plan_button.set_sensitive(true);
                match outcome {
                    Ok(Outcome::Plan(plan)) => {
                        let problems = plan.items.iter().filter(|i| i.problem.is_some()).count();
                        status.set_text(&match problems {
                            0 => "Check the plan, then press Run.".to_string(),
                            n => format!("Check the plan, then press Run. {n} action(s) cannot run and are unchecked."),
                        });
                        show_plan(plan);
                    }
                    Ok(Outcome::Message(text)) => status.set_text(&text),
                    Err(error) => {
                        status.add_css_class("error");
                        status.set_text(&error);
                    }
                }
            });
        }
    };
    let start = Rc::new(start);
    {
        let start = start.clone();
        entry.connect_activate(move |_| start());
    }
    plan_button.connect_clicked(move |_| start());
    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }
    {
        let (window, state) = (window.clone(), state.clone());
        let on_run = Rc::new(on_run);
        run.connect_clicked(move |_| {
            let checked: Vec<PlanItem> =
                state.items.borrow().iter().filter(|(_, c)| c.is_active()).map(|(i, _)| i.clone()).collect();
            window.close();
            on_run(checked);
        });
    }
    {
        let state = state.clone();
        window.connect_close_request(move |_| {
            state.cancelled.borrow().set(true);
            glib::Propagation::Proceed
        });
    }
    window.present();
    entry.grab_focus();
}
