// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! stscp for Ubuntu: a two-pane SFTP client on GTK 4 that drives the system OpenSSH client.

mod ai_exclusions;
mod activity;
mod ai_preview;
mod background;
mod batch_rename;
mod claude;
mod cleanup;
mod command_agent;
mod disk_usage;
mod drag;
mod duplicates;
mod error_help;
mod folder_sync;
mod http;
mod journal;
mod launchers;
mod llm;
mod local_model;
mod multi_server;
mod log_window;
mod permissions;
mod process;
mod quick_view;
mod remote_edit;
mod remote_model;
mod remote_path;
mod settings;
mod sha256;
mod site;
mod smart_search;
mod sorting;
mod ssh;
mod ssh_config;
mod transfer_queue;
mod ui;
mod util;
mod versions;

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use settings::Settings;
use site::SiteStore;
use ui::tabs::MainWindow;

pub const APP_ID: &str = "io.github.slaski20.stscp";

const CSS: &str = r#"
.stscp-panel.active { background-color: alpha(@theme_selected_bg_color, 0.06); }
.stscp-panel.drop-target {
    background-color: alpha(@theme_selected_bg_color, 0.12);
    box-shadow: inset 0 0 0 2px @theme_selected_bg_color;
}
.stscp-panel image.accent { color: @theme_selected_bg_color; }
image.success { color: #2ec27e; }
image.error { color: #e01b24; }
image.accent { color: @theme_selected_bg_color; }
"#;

fn install_style() {
    let Some(display) = gdk::Display::default() else { return };
    let provider = gtk::CssProvider::new();
    provider.load_from_data(CSS);
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    // Running from the source tree: find the icon next to the crate.
    let icons = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/icons");
    if icons.is_dir() {
        gtk::IconTheme::for_display(&display).add_search_path(icons);
    }
    gtk::Window::set_default_icon_name(APP_ID);
}

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(APP_ID).build();
    let settings: Rc<RefCell<Option<Rc<Settings>>>> = Rc::new(RefCell::new(None));
    let sites: Rc<RefCell<Option<Rc<RefCell<SiteStore>>>>> = Rc::new(RefCell::new(None));

    {
        let (settings, sites) = (settings.clone(), sites.clone());
        app.connect_startup(move |app| {
            glib::set_application_name("stscp");
            install_style();
            let prefs = Settings::load(None);
            let store = Rc::new(RefCell::new(SiteStore::new(None)));
            *settings.borrow_mut() = Some(prefs.clone());
            *sites.borrow_mut() = Some(store.clone());

            let new_window = gio::SimpleAction::new("new-window", None);
            {
                let (app, prefs, store) = (app.clone(), prefs.clone(), store.clone());
                new_window.connect_activate(move |_, _| {
                    MainWindow::new(&app, prefs.clone(), store.clone());
                });
            }
            app.add_action(&new_window);

            let open_settings = gio::SimpleAction::new("settings", None);
            {
                let (app, prefs) = (app.clone(), prefs.clone());
                open_settings.connect_activate(move |_, _| {
                    if let Some(window) = app.active_window() {
                        ui::window::show_settings(&window, prefs.clone());
                    }
                });
            }
            app.add_action(&open_settings);

            let about = gio::SimpleAction::new("about", None);
            {
                let app = app.clone();
                about.connect_activate(move |_, _| {
                    let dialog = gtk::AboutDialog::builder()
                        .program_name("stscp")
                        .logo_icon_name(APP_ID)
                        .version(env!("CARGO_PKG_VERSION"))
                        .comments("A lightweight two-pane SFTP client that uses the system OpenSSH client.")
                        .license_type(gtk::License::Apache20)
                        .modal(true)
                        .build();
                    if let Some(window) = app.active_window() {
                        dialog.set_transient_for(Some(&window));
                    }
                    dialog.present();
                });
            }
            app.add_action(&about);

            let quit = gio::SimpleAction::new("quit", None);
            {
                let app = app.clone();
                quit.connect_activate(move |_, _| {
                    // Closing each window ends its SSH master (see the close-request handler).
                    for window in app.windows() {
                        window.close();
                    }
                });
            }
            app.add_action(&quit);

            for (action, accels) in [
                ("app.new-window", &["<Ctrl>n"][..]),
                ("app.settings", &["<Ctrl>comma"]),
                ("app.quit", &["<Ctrl>q"]),
                ("win.view", &["F3"]),
                ("win.ai-preview", &["<Shift>F3"]),
                ("win.copy", &["F5"]),
                ("win.move", &["F6"]),
                ("win.rename", &["F2", "<Ctrl>Return"]),
                ("win.new-folder", &["F7", "<Ctrl><Shift>n"]),
                ("win.delete", &["F8"]),
                ("win.refresh", &["<Ctrl>r"]),
                ("win.toggle-hidden", &["<Ctrl>h"]),
                ("win.terminal", &["<Ctrl><Shift>t"]),
                ("win.site-manager", &["<Ctrl><Shift>s"]),
                ("win.disconnect", &["<Ctrl><Shift>d"]),
                ("win.focus-local", &["<Ctrl>1"]),
                ("win.focus-remote", &["<Ctrl>2"]),
                ("win.shortcuts", &["<Ctrl>question"]),
                ("win.command-bar", &["<Ctrl>k"]),
                ("win.smart-search", &["<Ctrl><Shift>f"]),
                ("win.undo", &["<Ctrl><Alt>z"]),
                ("win.edit", &["F4"]),
                ("win.quick-view", &["<Ctrl>y"]),
                ("win.batch-rename", &["<Shift>F2"]),
                ("win.compare-folders", &["<Ctrl><Shift>c"]),
                ("win.palette", &["<Ctrl><Shift>p"]),
                ("win.versions", &["<Ctrl><Shift>v"]),
                ("win.relay", &["<Ctrl><Shift>x"]),
                ("win.send-many", &["<Ctrl><Shift>u"]),
                ("win.new-tab", &["<Ctrl>t"]),
                ("win.close-tab", &["<Ctrl>w"]),
                ("win.next-tab", &["<Ctrl>Page_Down", "<Ctrl>Tab"]),
                ("win.previous-tab", &["<Ctrl>Page_Up", "<Ctrl><Shift>Tab"]),
            ] {
                app.set_accels_for_action(action, accels);
            }
        });
    }
    {
        let (settings, sites) = (settings.clone(), sites.clone());
        app.connect_activate(move |app| {
            // Every launch opens a window, like the macOS WindowGroup.
            let (Some(prefs), Some(store)) = (settings.borrow().clone(), sites.borrow().clone()) else { return };
            MainWindow::new(app, prefs, store);
        });
    }
    app.run()
}
