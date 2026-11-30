// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The AI preview window (Shift+F3; port of `AIPreviewView.swift`): Summarize, Explain, or
//! Compare the selected file with its version in the other panel; with several files selected,
//! Summarize Together or Compare Files; and, before an upload replaces configuration files on
//! the server, Review Changes. Each button reads bounded samples (see `ai_preview`) and only
//! then sends them; nothing is sent when the window opens, except that the review starts at
//! once because the user asked for it in the overwrite question.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::ai_preview::{self, Sample, Task};
use crate::background::blocking;
use crate::claude;
use crate::llm::Model;
use crate::remote_path;
use crate::ssh::SshSession;
use crate::ui::command_bar::{assistant_window, setup_view};
use crate::ui::explain::{markup_with_code, wrapped_label};

/// A file on either side.
#[derive(Clone)]
pub enum PreviewFile {
    Local(PathBuf),
    Remote { session: Arc<SshSession>, path: String },
}

impl PreviewFile {
    pub fn label(&self) -> String {
        match self {
            Self::Local(path) => format!("{} on this computer", path.display()),
            Self::Remote { path, .. } => format!("{path} on the server"),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Local(path) => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            Self::Remote { path, .. } => remote_path::name(path),
        }
    }

    fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    async fn read(&self, limit: usize, from_end: bool) -> Result<Sample, String> {
        let label = self.label();
        let (text, size) = match self.clone() {
            Self::Local(path) => blocking(move || ai_preview::read_local(&path, limit, from_end)).await?,
            Self::Remote { session, path } => {
                blocking(move || session.read_sample(&path, limit, from_end)).await.map_err(|e| e.to_string())?
            }
        };
        ai_preview::sample(&label, &text, size, from_end)
    }
}

/// What the window works on.
pub enum Mode {
    /// One file; `counterpart` is the same file in the other panel, for Compare.
    Single { file: PreviewFile, counterpart: Option<PreviewFile> },
    /// Several selected files (at most `ai_preview::MAX_FILES`).
    Many { files: Vec<PreviewFile>, left_out: Vec<String> },
    /// Configuration files an upload would replace: (local, server) pairs.
    Review(Vec<(PreviewFile, PreviewFile)>),
}

fn sent_note(samples: &[Sample], destination: &str) -> String {
    let parts: Vec<String> = samples
        .iter()
        .map(|s| {
            let size = glib::format_size(s.size);
            let sent = glib::format_size(s.text.len() as u64);
            match (s.truncated, s.from_end) {
                (false, _) => format!("all of {} ({size})", s.label),
                (true, true) => format!("the last {sent} of {} ({size})", s.label),
                (true, false) => format!("the first {sent} of {} ({size})", s.label),
            }
        })
        .collect();
    let hidden = ai_preview::hidden_count(samples);
    let hidden = match hidden {
        0 => String::new(),
        1 => " One secret value was hidden.".into(),
        n => format!(" {n} secret values were hidden."),
    };
    let parts = match parts.len() {
        0..=2 => parts.join(" and "),
        n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
    };
    format!("Sent {parts} to {destination}.{hidden}")
}

struct Button {
    widget: gtk::Button,
    task: Task,
    files: Vec<PreviewFile>,
}

/// `on_close` runs when the window closes (the overwrite question asks again after a review).
pub fn show(
    parent: &impl IsA<gtk::Window>,
    model: Result<Arc<dyn Model>, String>,
    mode: Mode,
    open_settings: impl Fn() + 'static,
    on_close: impl Fn() + 'static,
) {
    let title = match &mode {
        Mode::Single { file, .. } => format!("AI Preview — {}", file.name()),
        Mode::Many { files, .. } => format!("AI Preview — {} files", files.len()),
        Mode::Review(_) => "Check Before Overwriting".to_string(),
    };
    let (window, content) = assistant_window(parent, &title, 720, 560);
    let on_close = Rc::new(on_close);
    {
        let on_close = on_close.clone();
        window.connect_close_request(move |_| {
            on_close();
            glib::Propagation::Proceed
        });
    }
    let client = match model {
        Ok(model) => model,
        Err(hint) => {
            setup_view(
                &window,
                &content,
                &format!(
                    "AI preview summarizes logs, explains configuration files and compares versions of files, using \
                     Claude or a local Ollama model. {hint}"
                ),
                open_settings,
            );
            return;
        }
    };

    let heading = match &mode {
        Mode::Single { file, .. } => file.label(),
        Mode::Many { files, left_out } => {
            let names = files.iter().map(PreviewFile::name).collect::<Vec<_>>().join(", ");
            if left_out.is_empty() {
                names
            } else {
                format!("{names} (left out, on the AI exclusion list: {})", left_out.join(", "))
            }
        }
        Mode::Review(pairs) => format!(
            "Uploading replaces on the server: {}",
            pairs.iter().map(|(_, server)| server.label().trim_end_matches(" on the server").to_string()).collect::<Vec<_>>().join(", ")
        ),
    };
    let path = gtk::Label::new(Some(&heading));
    path.add_css_class("dim-label");
    path.set_xalign(0.0);
    path.set_selectable(true);
    path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    content.append(&path);

    let focus = gtk::Entry::new();
    focus.set_placeholder_text(Some(match &mode {
        Mode::Single { .. } => "Optional focus, e.g. “the latest errors” or “what does keepalive do?”",
        Mode::Many { .. } => "Optional question, e.g. “which errors repeat in these logs?” or “how do these configurations differ?”",
        Mode::Review(_) => "Optional focus, e.g. “can I still log in over SSH?”",
    }));
    content.append(&focus);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let mut buttons: Vec<Button> = Vec::new();
    let mut add = |label: &str, tooltip: &str, task: Task, files: Vec<PreviewFile>| {
        let widget = gtk::Button::with_label(label);
        widget.set_tooltip_text(Some(tooltip));
        row.append(&widget);
        buttons.push(Button { widget, task, files });
    };
    match &mode {
        Mode::Single { file, counterpart } => {
            add("Summarize", "What happened recently, errors first (reads the end of the file)", Task::Summarize, vec![file.clone()]);
            add("Explain", "What the file is and what its settings do", Task::Explain, vec![file.clone()]);
            // The local version first, so the model reads "this computer" before "the server".
            let mut pair = vec![file.clone()];
            pair.extend(counterpart.clone());
            pair.sort_by_key(PreviewFile::is_remote);
            let label = if file.is_remote() { "Compare with Local" } else { "Compare with Remote" };
            let tooltip = match counterpart {
                Some(other) => format!("Differences from {}", other.label()),
                None => "Select the other version in the other panel, or open its folder there; it must have the same name.".into(),
            };
            add(label, &tooltip, Task::Compare, pair);
            if counterpart.is_none() {
                buttons[2].widget.set_sensitive(false);
            }
        }
        Mode::Many { files, .. } => {
            add("Summarize Together", "Errors and problems across all files, newest first (reads the end of each)", Task::Summarize, files.clone());
            add("Compare Files", "How the files differ (reads the start of each)", Task::CompareAll, files.clone());
        }
        Mode::Review(pairs) => {
            let files = pairs.iter().flat_map(|(local, server)| [local.clone(), server.clone()]).collect();
            add("Review Changes", "What the upload changes and what could go wrong", Task::Review, files);
        }
    }
    let spinner = gtk::Spinner::new();
    row.append(&spinner);
    content.append(&row);

    let status = wrapped_label("", &["dim-label", "caption"]);
    status.set_visible(false);
    content.append(&status);
    let answer = wrapped_label("", &[]);
    answer.set_max_width_chars(-1);
    answer.set_valign(gtk::Align::Start);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&answer)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    content.append(&scrolled);

    let budget = match &mode {
        Mode::Single { .. } => format!(
            "at most {} KB of the file goes to {} (the end of it for Summarize, {} KB of each version for Compare)",
            ai_preview::SAMPLE_BYTES / 1024,
            client.destination(),
            ai_preview::COMPARE_BYTES / 1024
        ),
        Mode::Many { files, .. } => format!(
            "at most {} KB of each file goes to {}",
            Task::Summarize.bytes_for(files.len()) / 1024,
            client.destination()
        ),
        Mode::Review(pairs) => format!(
            "at most {} KB of each version goes to {}",
            Task::Review.bytes_for(pairs.len() * 2) / 1024,
            client.destination()
        ),
    };
    let start_note = if matches!(mode, Mode::Review(_)) { "The review starts when the window opens." } else { "Nothing is sent until you press a button." };
    content.append(&wrapped_label(
        &format!(
            "{start_note} Then {budget}. Binary files and private keys are refused, and values of settings such as \
             password, secret, token or api_key are replaced by [hidden by Stscp]."
        ),
        &["dim-label", "caption"],
    ));
    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bottom.set_halign(gtk::Align::End);
    let copy = gtk::Button::with_label("Copy Answer");
    copy.set_sensitive(false);
    let close = gtk::Button::with_label(if matches!(mode, Mode::Review(_)) { "Back to the Question" } else { "Close" });
    bottom.append(&copy);
    bottom.append(&close);
    content.append(&bottom);
    window.set_child(Some(&content));

    let run_id = Rc::new(Cell::new(0u64));
    let widgets: Vec<(gtk::Button, bool)> = buttons.iter().map(|b| (b.widget.clone(), b.widget.is_sensitive())).collect();
    let start = {
        let (focus, spinner, status, answer, copy, run_id) =
            (focus.clone(), spinner.clone(), status.clone(), answer.clone(), copy.clone(), run_id.clone());
        Rc::new(move |task: Task, files: Vec<PreviewFile>| {
            let id = run_id.get() + 1;
            run_id.set(id);
            for (button, _) in &widgets {
                button.set_sensitive(false);
            }
            spinner.start();
            answer.remove_css_class("error");
            answer.set_text("");
            copy.set_sensitive(false);
            status.set_visible(true);
            status.set_text(if files.len() == 1 { "Reading the file…" } else { "Reading the files…" });
            let (client, focus_text) = (client.clone(), focus.text().to_string());
            let (spinner, status, answer, copy, run_id, widgets) =
                (spinner.clone(), status.clone(), answer.clone(), copy.clone(), run_id.clone(), widgets.clone());
            let (limit, from_end) = (task.bytes_for(files.len()), task.reads_from_end());
            glib::spawn_future_local(async move {
                let mut samples = Vec::new();
                let mut failure = None;
                for file in &files {
                    match file.read(limit, from_end).await {
                        Ok(sample) => samples.push(sample),
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                }
                let result = match failure {
                    Some(error) => Err(error),
                    None => {
                        if run_id.get() == id {
                            status.set_text(&format!("Asking {}…", client.name()));
                        }
                        let (model, sent) = (client.clone(), samples.clone());
                        let language = claude::user_language();
                        blocking(move || ai_preview::ask(model.as_ref(), task, &sent, &focus_text, &language)).await
                    }
                };
                if run_id.get() != id {
                    return;
                }
                spinner.stop();
                for (button, sensitive) in &widgets {
                    button.set_sensitive(*sensitive);
                }
                match result {
                    Ok(text) => {
                        answer.set_markup(&markup_with_code(&text));
                        copy.set_sensitive(true);
                        let identical = task != Task::Summarize
                            && (ai_preview::identical(&samples).is_some()
                                || task == Task::Review && samples.chunks(2).all(|p| p.len() == 2 && p[0].text == p[1].text));
                        status.set_text(&if identical {
                            "Compared in Stscp; nothing was sent.".to_string()
                        } else {
                            sent_note(&samples, &client.destination())
                        });
                    }
                    Err(error) => {
                        answer.add_css_class("error");
                        answer.set_text(&error);
                        status.set_visible(false);
                    }
                }
            });
        })
    };
    let review = matches!(mode, Mode::Review(_));
    for button in &buttons {
        let (start, task, files) = (start.clone(), button.task, button.files.clone());
        button.widget.connect_clicked(move |_| start(task, files.clone()));
    }
    {
        let answer = answer.clone();
        copy.connect_clicked(move |button| button.clipboard().set_text(&answer.text()));
    }
    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    {
        let run_id = run_id.clone();
        window.connect_close_request(move |_| {
            run_id.set(run_id.get() + 1);
            glib::Propagation::Proceed
        });
    }
    window.present();
    focus.grab_focus();
    if review {
        if let Some(button) = buttons.first() {
            start(button.task, button.files.clone());
        }
    }
}
