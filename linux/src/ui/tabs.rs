// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The application window and its tabs (port of the tabbed `CommanderWindow` scene on macOS).
//! Every tab is a complete commander (local and remote panel, own connection, own Undo log);
//! window actions and shortcuts go to the tab in front. The tab bar shows once there are two.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::settings::Settings;
use crate::site::SiteStore;
use crate::ssh::SshSession;
use crate::ui::window::{CommanderWindow, ACTIONS};

pub struct MainWindow {
    pub window: gtk::ApplicationWindow,
    notebook: gtk::Notebook,
    tabs: RefCell<Vec<Rc<CommanderWindow>>>,
    settings: Rc<Settings>,
    sites: Rc<RefCell<SiteStore>>,
}

impl MainWindow {
    pub fn new(app: &gtk::Application, settings: Rc<Settings>, sites: Rc<RefCell<SiteStore>>) -> Rc<Self> {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("stscp")
            .default_width(1180)
            .default_height(720)
            .build();
        window.set_size_request(900, 560);
        let notebook = gtk::Notebook::new();
        notebook.set_scrollable(true);
        notebook.set_show_border(false);
        window.set_child(Some(&notebook));
        let main = Rc::new(Self { window, notebook, tabs: RefCell::new(Vec::new()), settings, sites });
        main.install_actions();
        {
            let weak = Rc::downgrade(&main);
            main.notebook.connect_switch_page(move |_, page, _| {
                let Some(main) = weak.upgrade() else { return };
                let page = page.clone();
                // After the switch, so the new tab is current when its chrome updates.
                glib::idle_add_local_once(move || {
                    if let Some(tab) = main.tabs.borrow().iter().find(|t| t.root.upcast_ref::<gtk::Widget>() == &page) {
                        main.make_current(tab);
                    }
                });
            });
        }
        // Closing the window must not leave any tab's SSH master running in the background.
        {
            let weak = Rc::downgrade(&main);
            main.window.connect_close_request(move |_| {
                if let Some(main) = weak.upgrade() {
                    for tab in main.tabs.borrow_mut().drain(..) {
                        tab.shutdown();
                    }
                }
                glib::Propagation::Proceed
            });
        }
        main.add_tab();
        main.window.present();
        main
    }

    /// The tab in front.
    pub fn current(&self) -> Option<Rc<CommanderWindow>> {
        let page = self.notebook.current_page()?;
        let widget = self.notebook.nth_page(Some(page))?;
        self.tabs.borrow().iter().find(|t| t.root.upcast_ref::<gtk::Widget>() == &widget).cloned()
    }

    fn make_current(&self, tab: &Rc<CommanderWindow>) {
        for other in self.tabs.borrow().iter() {
            other.set_current(Rc::ptr_eq(other, tab));
        }
        tab.refresh_window_state();
        tab.focus_active_panel();
    }

    pub fn add_tab(self: &Rc<Self>) {
        let tab = CommanderWindow::new(&self.window, self.settings.clone(), self.sites.clone());
        tab.set_host(Rc::downgrade(self));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        header.append(&tab.title_label);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        close.add_css_class("circular");
        close.set_tooltip_text(Some("Close Tab (Ctrl+W)"));
        {
            let (weak, tab) = (Rc::downgrade(self), Rc::downgrade(&tab));
            close.connect_clicked(move |_| {
                if let (Some(main), Some(tab)) = (weak.upgrade(), tab.upgrade()) {
                    main.close_tab(&tab);
                }
            });
        }
        header.append(&close);
        let index = self.notebook.append_page(&tab.root, Some(&header));
        self.notebook.set_tab_reorderable(&tab.root, true);
        self.tabs.borrow_mut().push(tab.clone());
        self.update_tab_bar();
        self.notebook.set_current_page(Some(index));
        self.make_current(&tab);
    }

    /// Closing the last tab closes the window.
    pub fn close_tab(&self, tab: &Rc<CommanderWindow>) {
        if self.tabs.borrow().len() <= 1 {
            self.window.close();
            return;
        }
        if let Some(page) = self.notebook.page_num(&tab.root) {
            self.notebook.remove_page(Some(page));
        }
        self.tabs.borrow_mut().retain(|t| !Rc::ptr_eq(t, tab));
        tab.shutdown();
        self.update_tab_bar();
        if let Some(current) = self.current() {
            self.make_current(&current);
        }
    }

    fn update_tab_bar(&self) {
        self.notebook.set_show_tabs(self.tabs.borrow().len() > 1);
    }

    /// Connected servers of the other tabs, for Copy to Another Server.
    pub fn other_connections(&self, except: &CommanderWindow) -> Vec<(String, Arc<SshSession>)> {
        self.tabs
            .borrow()
            .iter()
            .filter(|t| !std::ptr::eq(t.as_ref(), except))
            .filter_map(|t| t.connection())
            .collect()
    }

    fn install_actions(self: &Rc<Self>) {
        for (name, action) in ACTIONS {
            let simple = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            simple.connect_activate(move |_, _| {
                if let Some(tab) = weak.upgrade().and_then(|m| m.current()) {
                    tab.perform(action);
                }
            });
            self.window.add_action(&simple);
        }
        let tab_actions: [(&str, fn(&Rc<MainWindow>)); 4] = [
            ("new-tab", |m| m.add_tab()),
            ("close-tab", |m| {
                if let Some(tab) = m.current() {
                    m.close_tab(&tab);
                }
            }),
            ("next-tab", |m| m.step(1)),
            ("previous-tab", |m| m.step(-1)),
        ];
        for (name, run) in tab_actions {
            let simple = gio::SimpleAction::new(name, None);
            let weak: Weak<MainWindow> = Rc::downgrade(self);
            simple.connect_activate(move |_, _| {
                if let Some(main) = weak.upgrade() {
                    run(&main);
                }
            });
            self.window.add_action(&simple);
        }
        let palette = gio::SimpleAction::new("palette", None);
        let window = self.window.clone();
        palette.connect_activate(move |_, _| crate::ui::palette::show(&window));
        self.window.add_action(&palette);
        let shortcuts = gio::SimpleAction::new("shortcuts", None);
        let window = self.window.clone();
        shortcuts.connect_activate(move |_, _| crate::ui::window::show_shortcuts(&window));
        self.window.add_action(&shortcuts);
    }

    fn step(&self, by: i32) {
        let count = self.notebook.n_pages() as i32;
        if count < 2 {
            return;
        }
        let current = self.notebook.current_page().unwrap_or(0) as i32;
        self.notebook.set_current_page(Some(((current + by).rem_euclid(count)) as u32));
    }
}
