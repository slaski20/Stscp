// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The Activity Summary window (port of `ActivitySummaryView.swift`): the built-in summary and
//! tips at once, and the configured model's summary and suggestions only when asked.

use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;

use crate::activity::{self, Summary};
use crate::background::blocking;
use crate::llm::Model;
use crate::ui::explain::{markup_with_code, wrapped_label};

fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_xalign(0.0);
    label.set_margin_top(6);
    label
}

/// `prompt` is what the model gets (already filtered by the AI exclusion list); `model` is
/// `None` when no assistant is set up in Settings. Nothing is sent until the button is pressed.
pub fn show(parent: &impl IsA<gtk::Window>, summary: Summary, prompt: String, model: Option<Arc<dyn Model>>) {
    let window = gtk::Window::builder()
        .title("Activity Summary")
        .modal(true)
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(600)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(20);
    content.set_margin_bottom(20);
    content.set_margin_start(20);
    content.set_margin_end(20);

    let title = gtk::Label::new(Some("Activity Summary"));
    title.add_css_class("title-3");
    title.set_xalign(0.0);
    content.append(&title);
    for line in &summary.lines {
        content.append(&wrapped_label(line, &[]));
    }

    content.append(&heading("Tips"));
    if summary.tips.is_empty() {
        content.append(&wrapped_label("No suggestions: nothing in this activity calls for a change.", &["dim-label"]));
    }
    for tip in &summary.tips {
        let title = wrapped_label(&tip.title, &[]);
        title.set_markup(&format!("<b>{}</b>", markup_with_code(&tip.title)));
        content.append(&title);
        content.append(&wrapped_label(&tip.detail, &["dim-label"]));
    }

    let ask = gtk::Button::with_label("Ask");
    let spinner = gtk::Spinner::new();
    let answer = wrapped_label("", &[]);
    answer.set_visible(false);
    if let Some(model) = &model {
        let name = model.name();
        ask.set_label(&format!("Summarize and Suggest with {name}"));
        content.append(&heading(&name));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&ask);
        row.append(&spinner);
        content.append(&row);
        content.append(&answer);
        content.append(&wrapped_label(
            &format!(
                "Sends the summary and the last {} transfers (paths, sizes, times, errors) and the server changes to {}. \
                 Items on the Never send to the AI list are hidden.",
                activity::PROMPT_TRANSFERS,
                model.destination()
            ),
            &["dim-label", "caption"],
        ));
    } else {
        content.append(&wrapped_label(
            "To get a summary and suggestions from an AI model, set up Claude or Ollama in Settings (Ctrl+,).",
            &["dim-label", "caption"],
        ));
    }

    let close = gtk::Button::with_label("Close");
    close.add_css_class("suggested-action");
    close.set_halign(gtk::Align::End);
    close.set_margin_top(8);
    content.append(&close);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&content)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(680)
        .build();
    window.set_child(Some(&scrolled));
    window.set_default_widget(Some(&close));
    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);

    if let Some(model) = model {
        let prompt = Rc::new(prompt);
        let (button, spinner, answer) = (ask.clone(), spinner.clone(), answer.clone());
        ask.connect_clicked(move |_| {
            button.set_sensitive(false);
            spinner.start();
            answer.set_visible(false);
            let (model, prompt) = (model.clone(), prompt.as_ref().clone());
            let (button, spinner, answer) = (button.clone(), spinner.clone(), answer.clone());
            glib::spawn_future_local(async move {
                let result = blocking(move || activity::ask(model.as_ref(), &prompt)).await;
                spinner.stop();
                button.set_sensitive(true);
                match result {
                    Ok(text) => {
                        answer.remove_css_class("error");
                        answer.set_markup(&markup_with_code(&text));
                        button.set_label("Ask Again");
                    }
                    Err(error) => {
                        answer.add_css_class("error");
                        answer.set_text(&error);
                    }
                }
                answer.set_visible(true);
            });
        });
    }
    window.present();
}
