// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The "Explain" window for a failed operation (port of `ExplainErrorView.swift`): the built-in
//! explanation right away, and the configured model's on request (or at once when there is no
//! built-in one).

use std::rc::Rc;

use gtk::prelude::*;
use gtk::glib;

use crate::background::blocking;
use std::sync::Arc;

use crate::claude;
use crate::llm::Model;
use crate::error_help::{self, ErrorReport};

/// `code` spans become monospace; everything else is escaped.
pub fn markup_with_code(text: &str) -> String {
    let mut markup = String::new();
    for (index, part) in text.split('`').enumerate() {
        let escaped = glib::markup_escape_text(part);
        if index % 2 == 1 {
            markup.push_str(&format!("<tt>{escaped}</tt>"));
        } else {
            markup.push_str(&escaped);
        }
    }
    markup
}

pub fn wrapped_label(text: &str, css: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_markup(&markup_with_code(text));
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.set_selectable(true);
    label.set_max_width_chars(70);
    for class in css {
        label.add_css_class(class);
    }
    label
}

fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_xalign(0.0);
    label.set_margin_top(6);
    label
}

/// `host` fills in example commands of the built-in explanations. `on_close` runs once.
/// `model` is `None` when no assistant is set up in Settings.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    report: ErrorReport,
    host: Option<String>,
    model: Option<Arc<dyn Model>>,
    on_close: impl Fn() + 'static,
) {
    let window = gtk::Window::builder()
        .title("Explain Error")
        .modal(true)
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(560)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(20);
    content.set_margin_bottom(20);
    content.set_margin_start(20);
    content.set_margin_end(20);

    let title = gtk::Label::new(Some(&report.title));
    title.add_css_class("title-3");
    title.set_xalign(0.0);
    content.append(&title);
    content.append(&wrapped_label(report.message.trim(), &["dim-label", "monospace"]));

    let builtin = error_help::explain(&report.message, host.as_deref());
    match &builtin {
        Some(explanation) => {
            content.append(&heading("Likely cause"));
            content.append(&wrapped_label(&explanation.cause, &[]));
            content.append(&heading("How to fix it"));
            content.append(&wrapped_label(&explanation.fix, &[]));
        }
        None => content.append(&wrapped_label("stscp has no built-in explanation for this message.", &["dim-label"])),
    }

    let client = model;
    let ask = gtk::Button::with_label("Ask");
    let spinner = gtk::Spinner::new();
    let answer = wrapped_label("", &[]);
    answer.set_visible(false);
    if let Some(model) = &client {
        let name = model.name();
        ask.set_label(&format!("Ask {name}"));
        content.append(&heading(&name));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&ask);
        row.append(&spinner);
        content.append(&row);
        content.append(&answer);
        content.append(&wrapped_label(
            &format!("Sends this message and the site's address to {}; never passwords or keys.", model.destination()),
            &["dim-label", "caption"],
        ));
    } else {
        content.append(&wrapped_label(
            "To ask an AI model about messages like this, set up Claude or Ollama in Settings (Ctrl+,).",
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
        .max_content_height(640)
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
    let on_close = Rc::new(on_close);
    window.connect_close_request(move |_| {
        on_close();
        glib::Propagation::Proceed
    });

    if let Some(client) = client {
        let run = {
            let (ask, spinner, answer) = (ask.clone(), spinner.clone(), answer.clone());
            move || {
                ask.set_sensitive(false);
                spinner.start();
                answer.set_visible(false);
                let (client, report) = (client.clone(), report.clone());
                let (ask, spinner, answer) = (ask.clone(), spinner.clone(), answer.clone());
                glib::spawn_future_local(async move {
                    let language = claude::user_language();
                    let result = blocking(move || error_help::ask(client.as_ref(), &report, &language)).await;
                    spinner.stop();
                    ask.set_sensitive(true);
                    match result {
                        Ok(text) => {
                            answer.remove_css_class("error");
                            answer.set_markup(&markup_with_code(&text));
                            ask.set_label("Ask Again");
                        }
                        Err(error) => {
                            answer.add_css_class("error");
                            answer.set_text(&error);
                        }
                    }
                    answer.set_visible(true);
                });
            }
        };
        let run = Rc::new(run);
        {
            let run = run.clone();
            ask.connect_clicked(move |_| run());
        }
        // Nothing built in to show: ask straight away.
        if builtin.is_none() {
            run();
        }
    }
    window.present();
}
