// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The "What Happened Then?" window (port of `LogWindowView.swift`): a question about a time on
//! the server, the `find` command and timestamp window the model's fields turn into, and "Read
//! Logs and Ask", which runs the read-only search and `grep`, then sends the matching lines.
//! Nothing runs on the server before that button.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::ai_exclusions::AiExclusions;
use crate::background::blocking;
use crate::llm::{Model, ToolAnswer};
use crate::log_window::{self, LogQuery};
use crate::smart_search::SearchContext;
use crate::ssh::SshSession;
use crate::ui::command_bar::{assistant_window, setup_view};
use crate::ui::explain::{markup_with_code, wrapped_label};

pub fn show(
    parent: &impl IsA<gtk::Window>,
    model: Result<Arc<dyn Model>, String>,
    context: SearchContext,
    session: Arc<SshSession>,
    exclusions: AiExclusions,
    open_settings: impl Fn() + 'static,
) {
    let (window, content) = assistant_window(parent, "What Happened Then?", 720, 600);
    let client = match model {
        Ok(model) => model,
        Err(hint) => {
            setup_view(
                &window,
                &content,
                &format!(
                    "This window answers questions such as “what happened on the server yesterday at 3:00?” from the \
                     server's logs, using Claude or a local Ollama model. {hint}"
                ),
                open_settings,
            );
            return;
        }
    };
    let heading = gtk::Label::new(Some(&format!("Logs on {}", context.site)));
    heading.add_css_class("dim-label");
    heading.set_xalign(0.0);
    content.append(&heading);
    let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("e.g. “what happened on the server yesterday at 3:00?”"));
    let prepare = gtk::Button::with_label("Prepare");
    prepare.add_css_class("suggested-action");
    let spinner = gtk::Spinner::new();
    entry_row.append(&entry);
    entry_row.append(&prepare);
    entry_row.append(&spinner);
    content.append(&entry_row);

    let plan_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    plan_box.set_visible(false);
    let plan_text = wrapped_label("", &[]);
    plan_text.set_selectable(true);
    let command = gtk::Label::new(None);
    command.set_xalign(0.0);
    command.set_wrap(true);
    command.set_selectable(true);
    command.add_css_class("monospace");
    let run = gtk::Button::with_label("Read Logs and Ask");
    run.add_css_class("suggested-action");
    run.set_halign(gtk::Align::Start);
    plan_box.append(&plan_text);
    plan_box.append(&command);
    plan_box.append(&run);
    content.append(&plan_box);

    let status = wrapped_label("", &["dim-label", "caption"]);
    status.set_visible(false);
    content.append(&status);
    let answer = wrapped_label("", &[]);
    answer.set_max_width_chars(-1);
    answer.set_valign(gtk::Align::Start);
    answer.set_selectable(true);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&answer)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    content.append(&scrolled);
    content.append(&wrapped_label(
        &format!(
            "Prepare sends your question, the date and the panel folder to {}. Read Logs and Ask lists the log files \
             changed since then and reads only lines containing a timestamp from the window (`grep -F`), at most {} KB \
             from at most {} files; compressed logs and files on the AI exclusion list are skipped, and secret values \
             are hidden before the lines are sent.",
            client.destination(),
            log_window::TOTAL_BYTES / 1024,
            log_window::READ_FILES
        ),
        &["dim-label", "caption"],
    ));
    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bottom.set_halign(gtk::Align::End);
    let copy = gtk::Button::with_label("Copy Answer");
    copy.set_sensitive(false);
    let close = gtk::Button::with_label("Close");
    bottom.append(&copy);
    bottom.append(&close);
    content.append(&bottom);
    window.set_child(Some(&content));

    let query: Rc<RefCell<Option<(LogQuery, String)>>> = Rc::default();
    let generation = Rc::new(Cell::new(0u64));
    let context = Rc::new(context);
    let on_prepare = {
        let (entry, prepare, spinner, plan_box, plan_text, command, status, answer, copy) = (
            entry.clone(),
            prepare.clone(),
            spinner.clone(),
            plan_box.clone(),
            plan_text.clone(),
            command.clone(),
            status.clone(),
            answer.clone(),
            copy.clone(),
        );
        let (query, generation, context, client) = (query.clone(), generation.clone(), context.clone(), client.clone());
        move || {
            let request = entry.text().trim().to_string();
            if request.is_empty() {
                return;
            }
            let id = generation.get() + 1;
            generation.set(id);
            prepare.set_sensitive(false);
            spinner.start();
            plan_box.set_visible(false);
            answer.set_text("");
            answer.remove_css_class("error");
            copy.set_sensitive(false);
            status.set_visible(true);
            status.set_text(&format!("Asking {}…", client.name()));
            let (worker, asked, ctx) = (client.clone(), request.clone(), context.as_ref().clone());
            let (prepare, spinner, plan_box, plan_text, command, status, answer, query, generation) = (
                prepare.clone(),
                spinner.clone(),
                plan_box.clone(),
                plan_text.clone(),
                command.clone(),
                status.clone(),
                answer.clone(),
                query.clone(),
                generation.clone(),
            );
            glib::spawn_future_local(async move {
                let result = blocking(move || log_window::prepare(worker.as_ref(), &ctx, &asked)).await;
                if generation.get() != id {
                    return;
                }
                spinner.stop();
                prepare.set_sensitive(true);
                status.set_visible(false);
                match result {
                    Ok(ToolAnswer::Value(found)) => {
                        let prefixes = found.prefixes();
                        plan_text.set_markup(&markup_with_code(&format!(
                            "{}\nWindow (server clock): {}. Lines are read when they contain one of {} timestamp \
                             prefixes, e.g. `{}`.",
                            if found.summary.is_empty() { "Log search" } else { &found.summary },
                            found.window(),
                            prefixes.len(),
                            prefixes.first().cloned().unwrap_or_default()
                        )));
                        command.set_text(&found.find.display_command());
                        plan_box.set_visible(true);
                        *query.borrow_mut() = Some((found, request));
                    }
                    Ok(ToolAnswer::Message(text)) => answer.set_markup(&markup_with_code(&text)),
                    Err(error) => {
                        answer.add_css_class("error");
                        answer.set_text(&error);
                    }
                }
            });
        }
    };
    let on_prepare = Rc::new(on_prepare);
    {
        let on_prepare = on_prepare.clone();
        prepare.connect_clicked(move |_| on_prepare());
    }
    entry.connect_activate(move |_| on_prepare());
    {
        let (spinner, status, answer, copy, generation, prepare) =
            (spinner.clone(), status.clone(), answer.clone(), copy.clone(), generation.clone(), prepare.clone());
        let exclusions = Rc::new(exclusions);
        let home = context.home.clone();
        run.connect_clicked(move |button| {
            let Some((found, request)) = query.borrow().clone() else { return };
            let id = generation.get() + 1;
            generation.set(id);
            button.set_sensitive(false);
            prepare.set_sensitive(false);
            spinner.start();
            answer.set_text("");
            answer.remove_css_class("error");
            copy.set_sensitive(false);
            status.set_visible(true);
            status.set_text("Looking for log files…");
            let (session, client, exclusions, home) = (session.clone(), client.clone(), exclusions.clone(), home.clone());
            let (button, spinner, status, answer, copy, generation, prepare) =
                (button.clone(), spinner.clone(), status.clone(), answer.clone(), copy.clone(), generation.clone(), prepare.clone());
            glib::spawn_future_local(async move {
                let result: Result<(String, usize, usize, usize), String> = async {
                    let (worker, search) = (session.clone(), found.find.clone());
                    let (entries, _) = blocking(move || worker.find(&search, log_window::FILE_LIMIT)).await.map_err(|e| e.to_string())?;
                    let mut files: Vec<(String, u64)> = entries
                        .into_iter()
                        .filter(|e| !e.is_directory && log_window::is_readable(&e.name) && !exclusions.excludes(&e.name, Some(&home)))
                        .map(|e| (e.name, e.size))
                        .collect();
                    files.sort();
                    let listed: Vec<String> =
                        files.iter().map(|(path, size)| format!("{path} ({})", glib::format_size(*size))).collect();
                    let read: Vec<String> = files.iter().take(log_window::READ_FILES).map(|(p, _)| p.clone()).collect();
                    let fragments = if read.is_empty() {
                        Vec::new()
                    } else {
                        if generation.get() == id {
                            status.set_text(&format!("Reading {} log files…", read.len()));
                        }
                        let (worker, prefixes, per_file) = (session.clone(), found.prefixes(), log_window::per_file(read.len()));
                        blocking(move || worker.log_lines(&read, &prefixes, per_file)).await.map_err(|e| e.to_string())?
                    };
                    let lines: usize = fragments.iter().map(|f| f.text.lines().count()).sum();
                    let bytes: usize = fragments.iter().map(|f| f.text.len()).sum();
                    if generation.get() == id {
                        status.set_text(&format!("Asking {}…", client.name()));
                    }
                    let (worker, language, count) = (client.clone(), crate::claude::user_language(), fragments.len());
                    let text = blocking(move || log_window::answer(worker.as_ref(), &found, &request, &listed, &fragments, &language)).await?;
                    Ok((text, lines, count, bytes))
                }
                .await;
                if generation.get() != id {
                    return;
                }
                spinner.stop();
                button.set_sensitive(true);
                prepare.set_sensitive(true);
                match result {
                    Ok((text, lines, files, bytes)) => {
                        answer.set_markup(&markup_with_code(&text));
                        copy.set_sensitive(true);
                        status.set_text(&format!(
                            "Sent {lines} log lines ({}) from {files} files and the list of changed log files to {}.",
                            glib::format_size(bytes as u64),
                            client.destination()
                        ));
                    }
                    Err(error) => {
                        answer.add_css_class("error");
                        answer.set_text(&error);
                        status.set_visible(false);
                    }
                }
            });
        });
    }
    {
        let answer = answer.clone();
        copy.connect_clicked(move |button| button.clipboard().set_text(&answer.text()));
    }
    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    window.connect_close_request(move |_| {
        generation.set(generation.get() + 1);
        glib::Propagation::Proceed
    });
    window.present();
    entry.grab_focus();
}
