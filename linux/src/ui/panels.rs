// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The local and remote panels (port of `LocalPanelView.swift` and `RemotePanelView.swift`).

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::drag::{self, LocalEntry, RemoteEntry, RemotePayload};
use crate::launchers;
use crate::local_model::{LocalFileItem, LocalPanelModel};
use crate::remote_model::{ConnectionState, RemoteFileItem, RemotePanelModel};
use crate::sorting::SortKey;
use crate::ui::file_list::{Column, DragToken, FileList, Row};

impl Row for LocalFileItem {
    fn id(&self) -> String {
        LocalFileItem::id(self)
    }
    fn is_parent(&self) -> bool {
        self.is_parent
    }
}

impl Row for RemoteFileItem {
    fn id(&self) -> String {
        RemoteFileItem::id(self)
    }
    fn is_parent(&self) -> bool {
        self.is_parent
    }
}

fn format_size(size: Option<u64>) -> String {
    size.map(|s| glib::format_size(s).to_string()).unwrap_or_default()
}

fn format_time(time: Option<std::time::SystemTime>) -> String {
    time.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| glib::DateTime::from_unix_local(d.as_secs() as i64).ok())
        .and_then(|d| d.format("%x %H:%M").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Callbacks into the window, which owns command dispatch (`CommanderWindow::perform`).
pub struct PanelHooks<T> {
    pub activate: Box<dyn Fn()>,
    /// Items to transfer to the other panel; `true` moves instead of copying.
    pub transfer: Box<dyn Fn(Vec<T>, bool)>,
}

fn header_row(icon: &str, title: &str) -> (gtk::Box, gtk::Image) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let image = gtk::Image::from_icon_name(icon);
    let label = gtk::Label::new(Some(title));
    label.add_css_class("heading");
    row.append(&image);
    row.append(&label);
    (row, image)
}

fn path_entry() -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("Path"));
    entry.add_css_class("flat");
    entry
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(tooltip));
    button
}

fn panel_box() -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    panel.add_css_class("stscp-panel");
    panel
}

/// Clicking anywhere in the panel (or focusing it) makes it the active one.
fn track_activation(panel: &gtk::Box, activate: Rc<dyn Fn()>) {
    let click = gtk::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let on_click = activate.clone();
    click.connect_pressed(move |_, _, _, _| on_click());
    panel.add_controller(click);
    let focus = gtk::EventControllerFocus::new();
    focus.connect_enter(move |_| activate());
    panel.add_controller(focus);
}

/// Highlights the panel while something is dragged over it.
fn drop_target(panel: &gtk::Box, types: &[glib::Type], on_drop: impl Fn(&glib::Value) -> bool + 'static) {
    let target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
    target.set_types(types);
    {
        let panel = panel.clone();
        target.connect_enter(move |_, _, _| {
            panel.add_css_class("drop-target");
            gdk::DragAction::COPY
        });
    }
    {
        let panel = panel.clone();
        target.connect_leave(move |_| panel.remove_css_class("drop-target"));
    }
    {
        let panel = panel.clone();
        target.connect_drop(move |_, value, _, _| {
            panel.remove_css_class("drop-target");
            on_drop(value)
        });
    }
    panel.add_controller(target);
}

fn list_shortcuts(view: &gtk::ColumnView, panel_action_prefix: &str) {
    let controller = gtk::ShortcutController::new();
    for (trigger, action) in [
        ("Delete", "win.delete".to_string()),
        ("KP_Delete", "win.delete".to_string()),
        ("BackSpace", format!("{panel_action_prefix}.parent")),
    ] {
        controller.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string(trigger),
            Some(gtk::NamedAction::new(&action)),
        ));
    }
    view.add_controller(controller);
}

fn add_action(group: &gio::SimpleActionGroup, name: &str, handler: impl Fn() + 'static) {
    let action = gio::SimpleAction::new(name, None);
    action.connect_activate(move |_, _| handler());
    group.add_action(&action);
}

// MARK: - Local panel

pub struct LocalPanel {
    pub widget: gtk::Box,
    pub model: Rc<LocalPanelModel>,
    pub list: Rc<FileList<LocalFileItem>>,
    icon: gtk::Image,
    path: gtk::Entry,
    search: gtk::SearchEntry,
    shown_path: RefCell<PathBuf>,
}

impl LocalPanel {
    pub fn new(
        model: Rc<LocalPanelModel>,
        hooks: PanelHooks<LocalFileItem>,
        on_drop_download: impl Fn(RemotePayload) -> bool + 'static,
    ) -> Rc<Self> {
        let widget = panel_box();
        let header = gtk::Box::new(gtk::Orientation::Vertical, 8);
        header.set_margin_top(10);
        header.set_margin_bottom(10);
        header.set_margin_start(10);
        header.set_margin_end(10);
        let (top, icon) = header_row("computer-symbolic", "Local");
        let path = path_entry();
        let refresh = icon_button("view-refresh-symbolic", "Refresh");
        top.append(&path);
        top.append(&refresh);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Filter files"));
        header.append(&top);
        header.append(&search);
        widget.append(&header);
        widget.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let menu = gio::Menu::new();
        menu.append(Some("Open"), Some("local.open"));
        menu.append(Some("Copy to Remote"), Some("local.copy"));
        menu.append(Some("Move to Remote"), Some("local.move"));
        menu.append(Some("Show in File Manager"), Some("local.reveal"));
        menu.append(Some("Copy Path"), Some("local.copy-path"));
        menu.append(Some("Permissions…"), Some("win.permissions"));
        menu.append(Some("Send to Servers…"), Some("win.send-many"));
        let section = gio::Menu::new();
        section.append(Some("Go to Parent"), Some("local.parent"));
        menu.append_section(None, &section);

        let list = FileList::new(
            vec![
                Column {
                    title: "Name",
                    width: None,
                    align_end: false,
                    monospace: false,
                    text: |i: &LocalFileItem| i.name.clone(),
                    icon: Some(|i: &LocalFileItem| {
                        if i.is_parent {
                            "go-up-symbolic"
                        } else if i.is_directory {
                            "folder-symbolic"
                        } else {
                            "text-x-generic-symbolic"
                        }
                    }),
                    sort: Some(SortKey::Name),
                },
                Column {
                    title: "Size",
                    width: Some(90),
                    align_end: true,
                    monospace: false,
                    text: |i| if i.is_directory { String::new() } else { format_size(i.size) },
                    icon: None,
                    sort: Some(SortKey::Size),
                },
                Column { title: "Modified", width: Some(160), align_end: false, monospace: false,
                         text: |i| format_time(i.modified), icon: None, sort: Some(SortKey::Modified) },
                Column { title: "Kind", width: Some(140), align_end: false, monospace: false,
                         text: |i| i.kind.clone(), icon: None, sort: Some(SortKey::Kind) },
            ],
            &menu,
        );
        widget.append(&list.scrolled);
        list_shortcuts(&list.view, "local");
        {
            let model = model.clone();
            list.connect_sort_changed(move |order| model.set_sort(order));
        }

        let panel = Rc::new(Self {
            widget,
            model,
            list,
            icon,
            path,
            search,
            shown_path: RefCell::new(PathBuf::new()),
        });
        let hooks = Rc::new(hooks);
        let activate: Rc<dyn Fn()> = {
            let hooks = hooks.clone();
            Rc::new(move || (hooks.activate)())
        };
        track_activation(&panel.widget, activate.clone());

        {
            let model = panel.model.clone();
            refresh.connect_clicked(move |_| {
                model.reload();
            });
        }
        {
            let model = panel.model.clone();
            panel.path.connect_activate(move |entry| {
                let text = entry.text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                let expanded = if text == "~" {
                    glib::home_dir()
                } else if let Some(rest) = text.strip_prefix("~/") {
                    glib::home_dir().join(rest)
                } else {
                    PathBuf::from(text)
                };
                model.navigate(&expanded);
            });
        }
        {
            let model = panel.model.clone();
            panel.search.connect_search_changed(move |entry| {
                *model.query.borrow_mut() = entry.text().to_string();
                model.notify();
            });
        }
        {
            let (model, activate) = (panel.model.clone(), activate.clone());
            panel.list.connect_selection_changed(move |ids| {
                *model.selection.borrow_mut() = ids;
                activate();
            });
        }
        {
            let (model, activate) = (panel.model.clone(), activate.clone());
            panel.list.connect_activate(move |item| {
                activate();
                open_local(&model, &item);
            });
        }
        {
            let model = panel.model.clone();
            panel.list.set_drag_token(move |item| {
                // Dragging a row that's part of a multi-selection carries the whole selection.
                let selected = model.selected_items();
                let source = if selected.len() > 1 && selected.iter().any(|s| s.id() == item.id()) {
                    selected
                } else {
                    vec![item.clone()]
                };
                Some(drag::start_local(
                    source
                        .into_iter()
                        .map(|i| LocalEntry { path: i.path.to_string_lossy().into_owned(), is_directory: i.is_directory })
                        .collect(),
                ))
            });
        }
        drop_target(&panel.widget, &[DragToken::static_type()], move |value| {
            let Ok(token) = value.get::<DragToken>() else { return false };
            drag::remote_payload(&token.0).map(&on_drop_download).unwrap_or(false)
        });

        let group = gio::SimpleActionGroup::new();
        {
            let model = panel.model.clone();
            add_action(&group, "open", move || {
                if let Some(item) = model.selected_items().into_iter().next() {
                    open_local(&model, &item);
                }
            });
        }
        for (name, is_move) in [("copy", false), ("move", true)] {
            let (model, hooks) = (panel.model.clone(), hooks.clone());
            add_action(&group, name, move || {
                let items = model.selected_items();
                if !items.is_empty() {
                    (hooks.transfer)(items, is_move);
                }
            });
        }
        {
            let model = panel.model.clone();
            add_action(&group, "reveal", move || {
                if let Some(item) = model.selected_items().into_iter().next() {
                    launchers::reveal_in_file_manager(&item.path);
                }
            });
        }
        {
            let (model, widget) = (panel.model.clone(), panel.widget.clone());
            add_action(&group, "copy-path", move || {
                if let Some(item) = model.selected_items().into_iter().next() {
                    widget.clipboard().set_text(&item.path.to_string_lossy());
                }
            });
        }
        {
            let model = panel.model.clone();
            add_action(&group, "parent", move || model.go_parent());
        }
        panel.widget.insert_action_group("local", Some(&group));

        {
            let weak = Rc::downgrade(&panel);
            panel.model.connect_changed(move || {
                if let Some(panel) = weak.upgrade() {
                    panel.refresh();
                }
            });
        }
        panel.refresh();
        panel
    }

    pub fn refresh(&self) {
        let current = self.model.current();
        if *self.shown_path.borrow() != current {
            self.path.set_text(&current.to_string_lossy());
            *self.shown_path.borrow_mut() = current;
        }
        let query = self.model.query.borrow().clone();
        if self.search.text() != query {
            self.search.set_text(&query);
        }
        let selection: HashSet<String> = self.model.selection.borrow().clone();
        self.list.set_items(self.model.visible_items(), &selection);
    }

    pub fn set_active(&self, active: bool) {
        set_active_style(&self.widget, &self.icon, active);
    }

    pub fn focus_list(&self) {
        self.list.view.grab_focus();
    }
}

fn open_local(model: &LocalPanelModel, item: &LocalFileItem) {
    if item.is_parent {
        model.go_parent();
    } else if item.is_directory {
        model.navigate(&item.path);
    } else if let Err(error) = launchers::open_with_default_app(&item.path) {
        *model.error.borrow_mut() = Some(format!("Cannot open {}: {error}", item.name));
        model.notify();
    }
}

fn set_active_style(widget: &gtk::Box, icon: &gtk::Image, active: bool) {
    if active {
        widget.add_css_class("active");
        icon.add_css_class("accent");
    } else {
        widget.remove_css_class("active");
        icon.remove_css_class("accent");
    }
}

// MARK: - Remote panel

pub struct RemotePanel {
    pub widget: gtk::Box,
    pub model: Rc<RemotePanelModel>,
    pub list: Rc<FileList<RemoteFileItem>>,
    icon: gtk::Image,
    path: gtk::Entry,
    subtitle: gtk::Label,
    spinner: gtk::Spinner,
    refresh: gtk::Button,
    search: gtk::SearchEntry,
    stack: gtk::Stack,
    placeholder_icon: gtk::Image,
    placeholder_title: gtk::Label,
    placeholder_message: gtk::Label,
    placeholder_button: gtk::Button,
    explain_button: gtk::Button,
    on_explain: RefCell<Option<Rc<dyn Fn(String)>>>,
    shown_path: RefCell<String>,
    results_bar: gtk::Box,
    results_label: gtk::Label,
}

impl RemotePanel {
    pub fn new(
        model: Rc<RemotePanelModel>,
        window_id: u64,
        hooks: PanelHooks<RemoteFileItem>,
        on_open_site_manager: impl Fn() + 'static,
        on_drop_upload: impl Fn(Vec<LocalEntry>) + 'static,
    ) -> Rc<Self> {
        let widget = panel_box();
        let header = gtk::Box::new(gtk::Orientation::Vertical, 8);
        header.set_margin_top(10);
        header.set_margin_bottom(10);
        header.set_margin_start(10);
        header.set_margin_end(10);
        let (top, icon) = header_row("network-offline-symbolic", "Remote");
        let path = path_entry();
        let subtitle = gtk::Label::new(None);
        subtitle.add_css_class("dim-label");
        subtitle.set_hexpand(true);
        subtitle.set_xalign(0.0);
        let spinner = gtk::Spinner::new();
        let refresh = icon_button("view-refresh-symbolic", "Refresh");
        top.append(&path);
        top.append(&subtitle);
        top.append(&spinner);
        top.append(&refresh);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Filter files"));
        header.append(&top);
        header.append(&search);
        // Shown instead of the folder name while smart search results fill the list.
        let results_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let results_icon = gtk::Image::from_icon_name("system-search-symbolic");
        let results_label = gtk::Label::new(None);
        results_label.set_xalign(0.0);
        results_label.set_hexpand(true);
        results_label.set_wrap(true);
        results_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        let results_back = gtk::Button::with_label("Back to Folder");
        results_back.add_css_class("flat");
        results_bar.append(&results_icon);
        results_bar.append(&results_label);
        results_bar.append(&results_back);
        results_bar.set_visible(false);
        header.append(&results_bar);
        widget.append(&header);
        widget.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        {
            let model = model.clone();
            results_back.connect_clicked(move |_| model.clear_search());
        }

        let menu = gio::Menu::new();
        menu.append(Some("Open"), Some("remote.open"));
        menu.append(Some("Copy to Local"), Some("remote.copy"));
        menu.append(Some("Move to Local"), Some("remote.move"));
        menu.append(Some("Copy Path"), Some("remote.copy-path"));
        menu.append(Some("Permissions…"), Some("win.permissions"));
        menu.append(Some("Versions…"), Some("win.versions"));
        menu.append(Some("Copy to Another Server…"), Some("win.relay"));
        let section = gio::Menu::new();
        section.append(Some("Go to Parent"), Some("remote.parent"));
        menu.append_section(None, &section);

        let list = FileList::new(
            vec![
                Column {
                    title: "Name",
                    width: None,
                    align_end: false,
                    monospace: false,
                    text: |i: &RemoteFileItem| i.name.clone(),
                    icon: Some(|i: &RemoteFileItem| {
                        if i.is_parent {
                            "go-up-symbolic"
                        } else if i.is_symlink {
                            "emblem-symbolic-link"
                        } else if i.is_directory {
                            "folder-remote-symbolic"
                        } else {
                            "text-x-generic-symbolic"
                        }
                    }),
                    sort: Some(SortKey::Name),
                },
                Column {
                    title: "Size",
                    width: Some(90),
                    align_end: true,
                    monospace: false,
                    text: |i| if i.is_directory { String::new() } else { format_size(i.size) },
                    icon: None,
                    sort: Some(SortKey::Size),
                },
                Column { title: "Modified", width: Some(110), align_end: false, monospace: false,
                         text: |i| i.modified_raw.clone(), icon: None, sort: Some(SortKey::Modified) },
                Column { title: "Permissions", width: Some(100), align_end: false, monospace: true,
                         text: |i| i.permissions.clone(), icon: None, sort: Some(SortKey::Kind) },
            ],
            &menu,
        );
        list_shortcuts(&list.view, "remote");
        {
            let model = model.clone();
            list.connect_sort_changed(move |order| model.set_sort(order));
        }

        let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 12);
        placeholder.set_valign(gtk::Align::Center);
        placeholder.set_halign(gtk::Align::Center);
        placeholder.set_margin_start(24);
        placeholder.set_margin_end(24);
        let placeholder_icon = gtk::Image::new();
        placeholder_icon.set_pixel_size(48);
        placeholder_icon.add_css_class("dim-label");
        let placeholder_title = gtk::Label::new(None);
        placeholder_title.add_css_class("title-3");
        let placeholder_message = gtk::Label::new(None);
        placeholder_message.add_css_class("dim-label");
        placeholder_message.set_wrap(true);
        placeholder_message.set_justify(gtk::Justification::Center);
        placeholder_message.set_max_width_chars(50);
        let placeholder_button = gtk::Button::with_label("Site Manager…");
        placeholder_button.add_css_class("pill");
        placeholder_button.set_halign(gtk::Align::Center);
        placeholder.append(&placeholder_icon);
        placeholder.append(&placeholder_title);
        placeholder.append(&placeholder_message);
        let explain_button = gtk::Button::with_label("Explain");
        explain_button.add_css_class("pill");
        explain_button.set_tooltip_text(Some("What went wrong and how to fix it"));
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::Center);
        buttons.append(&placeholder_button);
        buttons.append(&explain_button);
        placeholder.append(&buttons);
        placeholder_button.connect_clicked(move |_| on_open_site_manager());

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&placeholder, Some("placeholder"));
        stack.add_named(&list.scrolled, Some("list"));
        widget.append(&stack);

        let panel = Rc::new(Self {
            widget,
            model,
            list,
            icon,
            path,
            subtitle,
            spinner,
            refresh,
            search,
            stack,
            placeholder_icon,
            placeholder_title,
            placeholder_message,
            placeholder_button,
            explain_button,
            on_explain: RefCell::new(None),
            shown_path: RefCell::new(String::new()),
            results_bar,
            results_label,
        });
        let hooks = Rc::new(hooks);
        let activate: Rc<dyn Fn()> = {
            let hooks = hooks.clone();
            Rc::new(move || (hooks.activate)())
        };
        track_activation(&panel.widget, activate.clone());

        {
            let weak = Rc::downgrade(&panel);
            panel.explain_button.connect_clicked(move |_| {
                let Some(panel) = weak.upgrade() else { return };
                let handler = panel.on_explain.borrow().clone();
                let state = panel.model.state.borrow().clone();
                if let (Some(handler), ConnectionState::Failed(message)) = (handler, state) {
                    handler(message);
                }
            });
        }
        {
            let model = panel.model.clone();
            panel.refresh.connect_clicked(move |_| {
                let model = model.clone();
                glib::spawn_future_local(async move {
                    model.refresh().await;
                });
            });
        }
        {
            let model = panel.model.clone();
            panel.path.connect_activate(move |entry| {
                let text = entry.text().trim().to_string();
                if text.is_empty() || !model.is_connected() {
                    return;
                }
                let model = model.clone();
                glib::spawn_future_local(async move { model.navigate(&text).await });
            });
        }
        {
            let model = panel.model.clone();
            panel.search.connect_search_changed(move |entry| {
                *model.query.borrow_mut() = entry.text().to_string();
                model.notify();
            });
        }
        {
            let (model, activate) = (panel.model.clone(), activate.clone());
            panel.list.connect_selection_changed(move |ids| {
                *model.selection.borrow_mut() = ids;
                activate();
            });
        }
        {
            let (model, activate) = (panel.model.clone(), activate.clone());
            panel.list.connect_activate(move |item| {
                activate();
                let model = model.clone();
                glib::spawn_future_local(async move { model.open(&item).await });
            });
        }
        {
            let model = panel.model.clone();
            panel.list.set_drag_token(move |item| {
                let selected = model.selected_items();
                let source = if selected.len() > 1 && selected.iter().any(|s| s.id() == item.id()) {
                    selected
                } else {
                    vec![item.clone()]
                };
                Some(drag::start_remote(RemotePayload {
                    entries: source
                        .into_iter()
                        .map(|i| RemoteEntry { path: i.path, is_directory: i.is_directory, size: i.size })
                        .collect(),
                    connection_token: model.connection_token(),
                    window_id,
                }))
            });
        }
        {
            let model = panel.model.clone();
            drop_target(&panel.widget, &[DragToken::static_type(), gdk::FileList::static_type()], move |value| {
                if !model.is_connected() {
                    return false;
                }
                if let Ok(token) = value.get::<DragToken>() {
                    return match drag::local_payload(&token.0) {
                        Some(entries) => {
                            on_drop_upload(entries);
                            true
                        }
                        None => false,
                    };
                }
                // Drags from outside the app, e.g. straight from the file manager.
                let Ok(files) = value.get::<gdk::FileList>() else { return false };
                let entries: Vec<LocalEntry> = files
                    .files()
                    .into_iter()
                    .filter_map(|f| f.path())
                    .map(|p| LocalEntry { is_directory: p.is_dir(), path: p.to_string_lossy().into_owned() })
                    .collect();
                if entries.is_empty() {
                    return false;
                }
                on_drop_upload(entries);
                true
            });
        }

        let group = gio::SimpleActionGroup::new();
        {
            let model = panel.model.clone();
            add_action(&group, "open", move || {
                if let Some(item) = model.selected_items().into_iter().next() {
                    let model = model.clone();
                    glib::spawn_future_local(async move { model.open(&item).await });
                }
            });
        }
        for (name, is_move) in [("copy", false), ("move", true)] {
            let (model, hooks) = (panel.model.clone(), hooks.clone());
            add_action(&group, name, move || {
                let items = model.selected_items();
                if !items.is_empty() {
                    (hooks.transfer)(items, is_move);
                }
            });
        }
        {
            let (model, widget) = (panel.model.clone(), panel.widget.clone());
            add_action(&group, "copy-path", move || {
                if let Some(item) = model.selected_items().into_iter().next() {
                    widget.clipboard().set_text(&item.path);
                }
            });
        }
        {
            let model = panel.model.clone();
            add_action(&group, "parent", move || {
                let model = model.clone();
                glib::spawn_future_local(async move { model.go_parent().await });
            });
        }
        panel.widget.insert_action_group("remote", Some(&group));

        {
            let weak = Rc::downgrade(&panel);
            panel.model.connect_changed(move || {
                if let Some(panel) = weak.upgrade() {
                    panel.refresh();
                }
            });
        }
        panel.refresh();
        panel
    }

    pub fn refresh(&self) {
        let state = self.model.state.borrow().clone();
        let connected = state == ConnectionState::Connected;
        let profile = self.model.profile.borrow().clone();
        self.icon.set_icon_name(Some(if connected { "network-server-symbolic" } else { "network-offline-symbolic" }));
        if connected {
            self.icon.add_css_class("success");
        } else {
            self.icon.remove_css_class("success");
        }
        self.path.set_visible(connected);
        self.search.set_visible(connected);
        self.refresh.set_visible(connected);
        self.subtitle.set_visible(!connected);
        self.subtitle.set_text(&profile.as_ref().map(|p| p.subtitle()).unwrap_or_default());
        if self.model.busy.get() {
            self.spinner.start();
            self.spinner.set_visible(true);
        } else {
            self.spinner.stop();
            self.spinner.set_visible(false);
        }

        let (icon, title, message, button) = match &state {
            ConnectionState::Disconnected => (
                "network-offline-symbolic",
                "Not connected",
                "Open the Site Manager to connect to an SFTP server.".to_string(),
                true,
            ),
            ConnectionState::Connecting => (
                "network-transmit-receive-symbolic",
                "Connecting…",
                profile.map(|p| p.subtitle()).unwrap_or_default(),
                false,
            ),
            ConnectionState::Failed(message) => ("dialog-warning-symbolic", "Connection failed", message.clone(), true),
            ConnectionState::Connected => ("", "", String::new(), false),
        };
        if connected {
            self.stack.set_visible_child_name("list");
        } else {
            self.placeholder_icon.set_icon_name(Some(icon));
            self.placeholder_title.set_text(title);
            self.placeholder_message.set_text(&message);
            self.placeholder_message.set_visible(!message.is_empty());
            self.placeholder_button.set_visible(button);
            self.explain_button.set_visible(matches!(state, ConnectionState::Failed(_)));
            self.stack.set_visible_child_name("placeholder");
        }

        let current = self.model.current_path();
        if *self.shown_path.borrow() != current {
            self.path.set_text(&current);
            *self.shown_path.borrow_mut() = current;
        }
        let query = self.model.query.borrow().clone();
        if self.search.text() != query {
            self.search.set_text(&query);
        }
        let results = self.model.search.borrow().as_ref().map(|s| {
            let count = match (s.items.len(), s.truncated) {
                (n, true) => format!("first {n} matches"),
                (1, false) => "1 match".to_string(),
                (n, false) => format!("{n} matches"),
            };
            format!("{} — {count} in {}", s.title, s.root)
        });
        self.results_bar.set_visible(connected && results.is_some());
        self.results_label.set_text(&results.unwrap_or_default());
        let selection: HashSet<String> = self.model.selection.borrow().clone();
        self.list.set_items(self.model.visible_items(), &selection);
    }

    pub fn set_active(&self, active: bool) {
        set_active_style(&self.widget, &self.icon, active);
    }

    pub fn focus_list(&self) {
        self.list.view.grab_focus();
    }

    /// Called with the message when "Explain" is pressed on a failed connection.
    pub fn set_explain_handler(&self, handler: impl Fn(String) + 'static) {
        *self.on_explain.borrow_mut() = Some(Rc::new(handler));
    }
}
