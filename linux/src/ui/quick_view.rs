// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The quick view panel under the file panels (Ctrl+Y; port of `QuickViewPanel.swift`): it follows
//! the selection of the active panel and shows text and logs (logs from their end) or images,
//! without an external editor. Remote files are read with a bounded `head`/`tail`; remote
//! images are downloaded into a private temporary folder that is removed right after loading.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::ai_preview;
use crate::background::blocking;
use crate::quick_view::{self, Kind, IMAGE_LIMIT, TEXT_LIMIT};
use crate::ssh::SshSession;

/// What the panel should show.
#[derive(Clone)]
pub enum Target {
    Nothing,
    Local { path: PathBuf, is_directory: bool },
    Remote { session: Arc<SshSession>, path: String, is_directory: bool, size: Option<u64> },
}

impl Target {
    /// Changes when the shown item or its listing (size, time) changes.
    fn key(&self, stamp: &str) -> String {
        match self {
            Self::Nothing => String::new(),
            Self::Local { path, .. } => format!("l:{}:{stamp}", path.display()),
            Self::Remote { session, path, .. } => format!("r:{:p}:{path}:{stamp}", Arc::as_ptr(session)),
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Nothing => String::new(),
            Self::Local { path, .. } => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            Self::Remote { path, .. } => crate::remote_path::name(path),
        }
    }
}

enum Content {
    /// Text, the note under the title, and whether to show its end (logs).
    Text(String, String, bool),
    Image(PathBuf, bool, String),
    Message(String),
}

pub struct QuickView {
    pub widget: gtk::Box,
    title: gtk::Label,
    note: gtk::Label,
    stack: gtk::Stack,
    text: gtk::TextView,
    text_scroll: gtk::ScrolledWindow,
    picture: gtk::Picture,
    message: gtk::Label,
    shown: RefCell<String>,
    request: Cell<u64>,
}

impl QuickView {
    pub fn new() -> Rc<Self> {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 4);
        widget.set_margin_start(8);
        widget.set_margin_end(8);
        widget.set_margin_top(4);
        widget.set_margin_bottom(4);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::new(Some("Quick View"));
        title.add_css_class("heading");
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let note = gtk::Label::new(None);
        note.add_css_class("dim-label");
        note.add_css_class("caption");
        note.set_hexpand(true);
        note.set_xalign(0.0);
        header.append(&title);
        header.append(&note);
        widget.append(&header);

        let text = gtk::TextView::new();
        text.set_editable(false);
        text.set_cursor_visible(false);
        text.set_monospace(true);
        text.set_wrap_mode(gtk::WrapMode::None);
        let text_scroll = gtk::ScrolledWindow::builder().child(&text).vexpand(true).build();
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_vexpand(true);
        let message = gtk::Label::new(Some("Select a file to see it here."));
        message.add_css_class("dim-label");
        message.set_wrap(true);
        let stack = gtk::Stack::new();
        stack.add_named(&text_scroll, Some("text"));
        stack.add_named(&picture, Some("image"));
        stack.add_named(&message, Some("message"));
        stack.set_visible_child_name("message");
        stack.set_vexpand(true);
        widget.append(&stack);
        Rc::new(Self {
            widget,
            title,
            note,
            stack,
            text,
            text_scroll,
            picture,
            message,
            shown: RefCell::new(String::new()),
            request: Cell::new(0),
        })
    }

    /// Shows `target` (after a short pause, so moving through a list stays quick). `stamp`
    /// identifies the listed version, e.g. size and time, so a changed file is read again.
    pub fn show(self: &Rc<Self>, target: Target, stamp: &str) {
        if !self.widget.is_visible() {
            return;
        }
        let key = target.key(stamp);
        if *self.shown.borrow() == key {
            return;
        }
        *self.shown.borrow_mut() = key;
        let request = self.request.get() + 1;
        self.request.set(request);
        let name = target.name();
        self.title.set_text(if name.is_empty() { "Quick View" } else { &name });
        self.note.set_text("");
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            glib::timeout_future(Duration::from_millis(120)).await;
            if weak.upgrade().map_or(true, |v| v.request.get() != request) {
                return;
            }
            let content = load(target).await;
            let Some(view) = weak.upgrade() else { return };
            if view.request.get() != request {
                if let Content::Image(path, true, _) = &content {
                    remove_copy(path);
                }
                return;
            }
            view.display(content);
        });
    }

    /// Forgets the shown item, e.g. when the panel is opened again.
    pub fn reset(&self) {
        self.shown.borrow_mut().clear();
    }

    fn display(&self, content: Content) {
        match content {
            Content::Text(text, note, at_end) => {
                self.text.buffer().set_text(&text);
                self.note.set_text(&note);
                self.stack.set_visible_child_name("text");
                // Logs are read from their end: show the newest lines once laid out.
                let adjustment = self.text_scroll.vadjustment();
                glib::timeout_add_local_once(Duration::from_millis(80), move || {
                    let value = if at_end { adjustment.upper() - adjustment.page_size() } else { 0.0 };
                    adjustment.set_value(value);
                });
            }
            Content::Image(path, temporary, note) => {
                match gdk::Texture::from_filename(&path) {
                    Ok(texture) => {
                        self.picture.set_paintable(Some(&texture));
                        self.note.set_text(&format!("{note}, {} × {} px", texture.width(), texture.height()));
                        self.stack.set_visible_child_name("image");
                    }
                    Err(_) => self.show_message("This image format cannot be shown."),
                }
                if temporary {
                    remove_copy(&path);
                }
            }
            Content::Message(text) => self.show_message(&text),
        }
    }

    fn show_message(&self, text: &str) {
        self.message.set_text(text);
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.stack.set_visible_child_name("message");
    }

}

fn remove_copy(path: &std::path::Path) {
    if let Some(folder) = path.parent() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

async fn load(target: Target) -> Content {
    let name = target.name();
    let from_end = quick_view::reads_from_end(&name);
    let note = |size: u64, shown: usize| quick_view::note(size, shown, from_end, |n| glib::format_size(n).to_string());
    match target {
        Target::Nothing => Content::Message("Select a file to see it here.".into()),
        Target::Local { is_directory: true, .. } | Target::Remote { is_directory: true, .. } => {
            Content::Message("A folder. Open it to see what is inside.".into())
        }
        Target::Local { path, .. } => {
            if quick_view::kind(&name) == Kind::Image {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                if size > IMAGE_LIMIT {
                    return Content::Message(format!("This image is too large for the quick view ({}).", glib::format_size(size)));
                }
                return Content::Image(path, false, glib::format_size(size).to_string());
            }
            match blocking(move || ai_preview::read_local(&path, TEXT_LIMIT, from_end)).await {
                Ok((text, size)) => match quick_view::text(&text, size, from_end) {
                    Ok(shown) => Content::Text(shown, note(size, text.len()), from_end),
                    Err(message) => Content::Message(message),
                },
                Err(error) => Content::Message(error),
            }
        }
        Target::Remote { session, path, size, .. } => {
            if quick_view::kind(&name) == Kind::Image {
                if size.is_some_and(|s| s > IMAGE_LIMIT) {
                    return Content::Message(format!(
                        "This image is too large for the quick view ({}).",
                        glib::format_size(size.unwrap_or(0))
                    ));
                }
                let label = size.map(|s| glib::format_size(s).to_string()).unwrap_or_default();
                return match blocking(move || session.download_preview_copy(&path)).await {
                    Ok(copy) => Content::Image(copy, true, label),
                    Err(error) => Content::Message(error.to_string()),
                };
            }
            match blocking(move || session.read_sample(&path, TEXT_LIMIT, from_end)).await {
                Ok((text, size)) => match quick_view::text(&text, size, from_end) {
                    Ok(shown) => Content::Text(shown, note(size, text.len()), from_end),
                    Err(message) => Content::Message(message),
                },
                Err(error) => Content::Message(error.to_string()),
            }
        }
    }
}
