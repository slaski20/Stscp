// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Editing saved sites and connecting (port of `SiteManagerView.swift`). Edits are saved as
//! they are typed; the password is kept outside the profile, so it can never reach `sites.json`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::site::{session_passwords, AuthMethod, SiteProfile, SiteStore};
use crate::ssh_config;
use crate::ui::dialogs;

struct Fields {
    name: gtk::Entry,
    host: gtk::Entry,
    port: gtk::SpinButton,
    username: gtk::Entry,
    jump: gtk::Entry,
    key_method: gtk::ToggleButton,
    password_method: gtk::ToggleButton,
    key_box: gtk::Box,
    identity: gtk::Entry,
    password_box: gtk::Box,
    password: gtk::PasswordEntry,
    remote_path: gtk::Entry,
}

struct SiteManager {
    window: gtk::Window,
    store: Rc<RefCell<SiteStore>>,
    sidebar: gtk::ListBox,
    remove: gtk::Button,
    connect: gtk::Button,
    fields: Fields,
    draft: RefCell<SiteProfile>,
    /// An untouched blank form shown when no site exists; it is not saved until edited.
    placeholder: RefCell<Option<SiteProfile>>,
    /// Set while fields are filled from a profile, so that does not count as an edit.
    loading: Cell<bool>,
}

fn section_title(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_xalign(0.0);
    label.set_margin_top(8);
    label
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("dim-label");
    label.add_css_class("caption");
    label.set_wrap(true);
    label.set_xalign(0.0);
    label.set_max_width_chars(48);
    label
}

fn labeled(grid: &gtk::Grid, row: i32, title: &str, widget: &impl IsA<gtk::Widget>) {
    let label = gtk::Label::new(Some(title));
    label.set_xalign(1.0);
    label.add_css_class("dim-label");
    grid.attach(&label, 0, row, 1, 1);
    widget.set_hexpand(true);
    grid.attach(widget, 1, row, 1, 1);
}

/// `on_connect` gets the password only for password sites; it is never stored in the profile.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    store: Rc<RefCell<SiteStore>>,
    on_connect: impl Fn(SiteProfile, Option<String>) + 'static,
) {
    let window = gtk::Window::builder()
        .title("Site Manager")
        .modal(true)
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(680)
        .default_height(480)
        .build();

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.set_vexpand(true);

    let side = gtk::Box::new(gtk::Orientation::Vertical, 0);
    side.set_size_request(210, -1);
    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    let sidebar_scroll = gtk::ScrolledWindow::builder().child(&sidebar).vexpand(true).build();
    side.append(&sidebar_scroll);
    let side_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    side_buttons.set_margin_top(6);
    side_buttons.set_margin_bottom(6);
    side_buttons.set_margin_start(6);
    let add = gtk::Button::from_icon_name("list-add-symbolic");
    add.add_css_class("flat");
    add.set_tooltip_text(Some("Add site"));
    let remove = gtk::Button::from_icon_name("list-remove-symbolic");
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Remove site"));
    let import = gtk::Button::from_icon_name("document-open-symbolic");
    import.add_css_class("flat");
    import.set_tooltip_text(Some("Import hosts from ~/.ssh/config"));
    side_buttons.append(&add);
    side_buttons.append(&remove);
    side_buttons.append(&import);
    side.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    side.append(&side_buttons);
    body.append(&side);
    body.append(&gtk::Separator::new(gtk::Orientation::Vertical));

    let form = gtk::Box::new(gtk::Orientation::Vertical, 6);
    form.set_margin_top(12);
    form.set_margin_bottom(12);
    form.set_margin_start(16);
    form.set_margin_end(16);

    form.append(&section_title("Site"));
    let site_grid = gtk::Grid::builder().row_spacing(6).column_spacing(12).build();
    let name = gtk::Entry::new();
    let host = gtk::Entry::new();
    let port = gtk::SpinButton::with_range(1.0, 65535.0, 1.0);
    port.set_numeric(true);
    let username = gtk::Entry::new();
    labeled(&site_grid, 0, "Name", &name);
    labeled(&site_grid, 1, "Host", &host);
    labeled(&site_grid, 2, "Port", &port);
    let jump = gtk::Entry::new();
    jump.set_placeholder_text(Some("Optional: user@bastion.example.com:22"));
    jump.set_tooltip_text(Some("ProxyJump: connect through this server first. Several jump hosts are separated by commas."));
    labeled(&site_grid, 3, "Username", &username);
    labeled(&site_grid, 4, "Jump host", &jump);
    form.append(&site_grid);

    form.append(&section_title("Authentication"));
    let methods = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    methods.add_css_class("linked");
    let key_method = gtk::ToggleButton::with_label("SSH key / agent");
    let password_method = gtk::ToggleButton::with_label("Password");
    password_method.set_group(Some(&key_method));
    key_method.set_hexpand(true);
    password_method.set_hexpand(true);
    methods.append(&key_method);
    methods.append(&password_method);
    form.append(&methods);

    let key_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    key_box.append(&caption("Uses SSH keys or ssh-agent. Leave the identity file empty to rely on your default keys / agent."));
    let identity_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let identity = gtk::Entry::new();
    identity.set_placeholder_text(Some("Identity file (optional)"));
    identity.set_hexpand(true);
    let choose = gtk::Button::with_label("Choose…");
    identity_row.append(&identity);
    identity_row.append(&choose);
    key_box.append(&identity_row);
    form.append(&key_box);

    let password_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let password = gtk::PasswordEntry::new();
    password.set_show_peek_icon(true);
    password.set_placeholder_text(Some("Password"));
    password_box.append(&password);
    password_box.append(&caption("Kept in memory only until stscp quits. It is never saved to disk or a keyring."));
    form.append(&password_box);

    form.append(&section_title("Remote Path"));
    let remote_path = gtk::Entry::new();
    remote_path.set_placeholder_text(Some("Initial directory (. for home)"));
    form.append(&remote_path);

    let form_scroll = gtk::ScrolledWindow::builder()
        .child(&form)
        .hexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    body.append(&form_scroll);
    root.append(&body);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.set_margin_top(10);
    footer.set_margin_bottom(10);
    footer.set_margin_start(12);
    footer.set_margin_end(12);
    let close = gtk::Button::with_label("Close");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let connect = gtk::Button::with_label("Connect");
    connect.add_css_class("suggested-action");
    footer.append(&close);
    footer.append(&spacer);
    footer.append(&connect);
    root.append(&footer);
    window.set_child(Some(&root));
    window.set_default_widget(Some(&connect));

    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);

    let manager = Rc::new(SiteManager {
        window: window.clone(),
        store,
        sidebar,
        remove,
        connect: connect.clone(),
        fields: Fields {
            name,
            host,
            port,
            username,
            jump,
            key_method,
            password_method,
            key_box,
            identity,
            password_box,
            password,
            remote_path,
        },
        draft: RefCell::new(SiteProfile::default()),
        placeholder: RefCell::new(None),
        loading: Cell::new(false),
    });

    let first = manager.store.borrow().sites.first().cloned();
    match first {
        Some(site) => manager.load(site),
        None => {
            let blank = SiteProfile::default();
            *manager.placeholder.borrow_mut() = Some(blank.clone());
            manager.load(blank);
        }
    }
    manager.rebuild_sidebar();

    {
        let window = window.clone();
        close.connect_clicked(move |_| window.close());
    }
    {
        let manager = manager.clone();
        let on_connect = Rc::new(on_connect);
        connect.connect_clicked(move |_| {
            if !manager.can_connect() {
                return;
            }
            let draft = manager.draft.borrow().clone();
            manager.store.borrow_mut().upsert(&draft);
            let password = (draft.auth_method == AuthMethod::Password).then(|| manager.fields.password.text().to_string());
            manager.window.close();
            on_connect(draft, password);
        });
    }
    {
        let manager = manager.clone();
        manager.clone().sidebar.connect_row_selected(move |_, row| {
            if manager.loading.get() {
                return;
            }
            let Some(row) = row else { return };
            let id = row.widget_name().to_string();
            let site = manager.store.borrow().sites.iter().find(|s| s.id == id).cloned();
            if let Some(site) = site {
                manager.load(site);
                manager.update_buttons();
            }
        });
    }
    {
        let manager = manager.clone();
        add.connect_clicked(move |_| {
            let site = SiteProfile::default();
            manager.store.borrow_mut().upsert(&site);
            *manager.placeholder.borrow_mut() = None;
            manager.load(site);
            manager.rebuild_sidebar();
            manager.fields.name.grab_focus();
        });
    }
    {
        let manager = manager.clone();
        manager.clone().remove.connect_clicked(move |_| {
            let id = manager.draft.borrow().id.clone();
            if !manager.store.borrow().sites.iter().any(|s| s.id == id) {
                return;
            }
            manager.store.borrow_mut().delete(&id);
            session_passwords::remove(&id);
            let first = manager.store.borrow().sites.first().cloned();
            match first {
                Some(site) => manager.load(site),
                None => {
                    // Without this the autosave would immediately recreate a "New Site".
                    let blank = SiteProfile::default();
                    *manager.placeholder.borrow_mut() = Some(blank.clone());
                    manager.load(blank);
                }
            }
            manager.rebuild_sidebar();
        });
    }
    {
        let manager = manager.clone();
        import.connect_clicked(move |_| manager.show_import());
    }
    {
        let manager = manager.clone();
        choose.connect_clicked(move |_| {
            let weak = Rc::downgrade(&manager);
            dialogs::choose_file(&manager.window, "Choose SSH Private Key", Some(&glib::home_dir().join(".ssh")),
                move |path| {
                    if let Some(manager) = weak.upgrade() {
                        manager.fields.identity.set_text(&path.to_string_lossy());
                    }
                });
        });
    }

    for entry in [
        &manager.fields.name,
        &manager.fields.host,
        &manager.fields.username,
        &manager.fields.jump,
        &manager.fields.identity,
        &manager.fields.remote_path,
    ] {
        let weak = Rc::downgrade(&manager);
        entry.connect_changed(move |_| {
            if let Some(manager) = weak.upgrade() {
                manager.edited();
            }
        });
        entry.set_activates_default(true);
    }
    {
        let weak = Rc::downgrade(&manager);
        manager.fields.port.connect_value_changed(move |_| {
            if let Some(manager) = weak.upgrade() {
                manager.edited();
            }
        });
    }
    // GTK deactivates the previously active button of a group before activating the new one,
    // so the old button's "toggled" fires while the new one is still inactive: listen to both.
    for method in [&manager.fields.key_method, &manager.fields.password_method] {
        let weak = Rc::downgrade(&manager);
        method.connect_toggled(move |_| {
            if let Some(manager) = weak.upgrade() {
                manager.edited();
            }
        });
    }
    {
        let weak = Rc::downgrade(&manager);
        manager.fields.password.connect_changed(move |_| {
            if let Some(manager) = weak.upgrade() {
                manager.update_buttons();
            }
        });
        manager.fields.password.set_activates_default(true);
    }
    manager.update_buttons();
    window.present();
}

impl SiteManager {
    /// Lists the named hosts of `~/.ssh/config`; the checked ones become sites.
    fn show_import(self: &Rc<Self>) {
        let home = glib::home_dir();
        let path = home.join(".ssh/config");
        let hosts = match ssh_config::load(&path, &home) {
            Ok(hosts) => hosts,
            Err(error) => {
                dialogs::message(&self.window, "Nothing to import", &error);
                return;
            }
        };
        if hosts.is_empty() {
            dialogs::message(&self.window, "Nothing to import", "~/.ssh/config names no hosts (only patterns such as Host *).");
            return;
        }
        let user = std::env::var("USER").unwrap_or_else(|_| glib::user_name().to_string_lossy().into_owned());
        let (window, content) = crate::ui::command_bar::assistant_window(&self.window, "Import from ~/.ssh/config", 560, 480);
        let title = gtk::Label::new(Some("Import hosts from ~/.ssh/config"));
        title.add_css_class("title-3");
        title.set_xalign(0.0);
        content.append(&title);
        content.append(&caption(
            "Each checked host becomes a site with its host name, user, port, identity file and jump host \
             (ProxyJump). Hosts that are already saved are unchecked.",
        ));
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        let mut checks = Vec::new();
        for host in &hosts {
            let profile = host.profile(&user);
            let saved = host.is_saved(&self.store.borrow().sites, &user);
            let mut subtitle = profile.subtitle();
            if let Some(jump) = profile.jump() {
                subtitle.push_str(&format!(" through {jump}"));
            }
            if saved {
                subtitle.push_str(" · already saved");
            }
            for note in &host.notes {
                subtitle.push_str(&format!(" · {note}"));
            }
            let check = gtk::CheckButton::new();
            check.set_active(!saved && profile.is_valid());
            check.set_sensitive(profile.is_valid());
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let name = gtk::Label::new(Some(&host.alias));
            name.set_xalign(0.0);
            let detail = caption(&subtitle);
            text.append(&name);
            text.append(&detail);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            row.set_margin_start(6);
            row.append(&check);
            row.append(&text);
            list.append(&row);
            checks.push((check, profile));
        }
        let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
        scroll.set_has_frame(true);
        content.append(&scroll);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("Cancel");
        let import = gtk::Button::with_label("Import");
        import.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&import);
        content.append(&buttons);
        window.set_child(Some(&content));
        {
            let window = window.clone();
            cancel.connect_clicked(move |_| window.close());
        }
        {
            let (manager, window) = (self.clone(), window.clone());
            import.connect_clicked(move |_| {
                let chosen: Vec<SiteProfile> =
                    checks.iter().filter(|(c, _)| c.is_active()).map(|(_, p)| p.clone()).collect();
                window.close();
                if chosen.is_empty() {
                    return;
                }
                for profile in &chosen {
                    manager.store.borrow_mut().upsert(profile);
                }
                *manager.placeholder.borrow_mut() = None;
                manager.load(chosen[0].clone());
                manager.rebuild_sidebar();
            });
        }
        window.present();
    }

    fn load(&self, site: SiteProfile) {
        self.loading.set(true);
        let f = &self.fields;
        f.name.set_text(&site.name);
        f.host.set_text(&site.host);
        f.port.set_value(site.port.clamp(1, 65535) as f64);
        f.username.set_text(&site.username);
        f.jump.set_text(&site.proxy_jump);
        f.key_method.set_active(site.auth_method == AuthMethod::Key);
        f.password_method.set_active(site.auth_method == AuthMethod::Password);
        f.identity.set_text(&site.identity_file);
        f.remote_path.set_text(&site.remote_path);
        f.password.set_text(&session_passwords::get(&site.id).unwrap_or_default());
        *self.draft.borrow_mut() = site;
        self.loading.set(false);
        self.update_buttons();
    }

    fn edited(&self) {
        if self.loading.get() {
            return;
        }
        let f = &self.fields;
        let updated = {
            let mut draft = self.draft.borrow_mut();
            draft.name = f.name.text().to_string();
            draft.host = f.host.text().trim().to_string();
            draft.port = f.port.value_as_int() as i64;
            draft.username = f.username.text().trim().to_string();
            draft.proxy_jump = f.jump.text().trim().to_string();
            draft.auth_method = if f.password_method.is_active() { AuthMethod::Password } else { AuthMethod::Key };
            draft.identity_file = f.identity.text().to_string();
            draft.remote_path = f.remote_path.text().to_string();
            draft.clone()
        };
        if self.placeholder.borrow().as_ref() == Some(&updated) {
            self.update_buttons();
            return;
        }
        *self.placeholder.borrow_mut() = None;
        let is_new = !self.store.borrow().sites.iter().any(|s| s.id == updated.id);
        self.store.borrow_mut().upsert(&updated);
        if is_new {
            self.rebuild_sidebar();
        } else {
            self.update_sidebar_row(&updated);
        }
        self.update_buttons();
    }

    fn can_connect(&self) -> bool {
        let draft = self.draft.borrow();
        draft.is_valid() && (draft.auth_method == AuthMethod::Key || !self.fields.password.text().is_empty())
    }

    fn update_buttons(&self) {
        let password_auth = self.draft.borrow().auth_method == AuthMethod::Password;
        self.fields.key_box.set_visible(!password_auth);
        self.fields.password_box.set_visible(password_auth);
        self.connect.set_sensitive(self.can_connect());
        let id = self.draft.borrow().id.clone();
        self.remove.set_sensitive(self.store.borrow().sites.iter().any(|s| s.id == id));
    }

    fn row_for(site: &SiteProfile) -> gtk::ListBoxRow {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
        content.set_margin_top(4);
        content.set_margin_bottom(4);
        let title = gtk::Label::new(Some(&site.name));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let subtitle = gtk::Label::new(Some(&site.subtitle()));
        subtitle.set_xalign(0.0);
        subtitle.add_css_class("dim-label");
        subtitle.add_css_class("caption");
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        content.append(&title);
        content.append(&subtitle);
        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&content));
        row.set_widget_name(&site.id);
        row
    }

    fn rebuild_sidebar(&self) {
        self.loading.set(true);
        while let Some(child) = self.sidebar.first_child() {
            self.sidebar.remove(&child);
        }
        let current = self.draft.borrow().id.clone();
        for site in self.store.borrow().sites.iter() {
            let row = Self::row_for(site);
            self.sidebar.append(&row);
            if site.id == current {
                self.sidebar.select_row(Some(&row));
            }
        }
        self.loading.set(false);
        self.update_buttons();
    }

    fn update_sidebar_row(&self, site: &SiteProfile) {
        let mut child = self.sidebar.first_child();
        while let Some(widget) = child {
            if widget.widget_name() == site.id.as_str() {
                if let Some(content) = widget.downcast_ref::<gtk::ListBoxRow>().and_then(|r| r.child()) {
                    if let Some(title) = content.first_child().and_downcast::<gtk::Label>() {
                        title.set_text(&site.name);
                        if let Some(subtitle) = title.next_sibling().and_downcast::<gtk::Label>() {
                            subtitle.set_text(&site.subtitle());
                        }
                    }
                }
                return;
            }
            child = widget.next_sibling();
        }
    }
}
