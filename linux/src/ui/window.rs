// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The main window: toolbar, both panels, transfer list and function-key bar (port of
//! `CommanderView.swift`). All commands go through `CommanderWindow::perform`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::ai_exclusions::AiExclusions;
use crate::background::blocking;
use crate::claude;
use crate::command_agent::{self, ActionKind, AgentContext, LiveWorkspace, PlanItem, RemoteContext};
use crate::drag::{LocalEntry, RemoteEntry, RemotePayload};
use crate::error_help::{self, ErrorReport};
use crate::journal;
use crate::launchers;
use crate::local_model::LocalPanelModel;
use crate::remote_model::{RemoteFileItem, RemotePanelModel};
use crate::remote_path;
use crate::settings::Settings;
use crate::site::SiteStore;
use crate::ssh::{Direction, ItemKind, SshSession};
use crate::batch_rename;
use crate::remote_edit::EditedFile;
use crate::transfer_queue::{trash_with_gio, TransferQueue, TransferState, TransferTask};
use crate::ui::dialogs::{self, ButtonStyle};
use crate::ui::panels::{LocalPanel, PanelHooks, RemotePanel};
use crate::ui::transfer_view::TransferView;
use crate::smart_search::SearchContext;
use crate::ui::ai_preview::{self, PreviewFile};
use crate::ui::folder_sync::SyncRun;
use crate::ui::quick_view::{QuickView, Target};
use crate::ui::permissions as permissions_dialog;
use crate::ui::{batch_rename as rename_window, command_bar, explain, folder_sync as sync_window, settings_window, site_manager, smart_search};
use crate::util::name_list;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Local,
    Remote,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Transfers the active panel's selection to the other panel (upload or download).
    Copy,
    /// Like `Copy`, then removes the source once the copy is verified.
    Move,
    Rename,
    Delete,
    NewFolder,
    Refresh,
    /// Opens a terminal in the active panel's folder: locally, or over SSH for the remote panel.
    OpenTerminal,
    /// Opens the selected file in the editor chosen in Settings (remote files via a temporary copy).
    ViewFile,
    SiteManager,
    Disconnect,
    ToggleHidden,
    FocusLocal,
    FocusRemote,
    /// Asks Claude to plan a request in plain words (Ctrl+K); runs only what the user approves.
    CommandBar,
    /// Turns a description of files into a `find` on the server (Ctrl+Shift+F); runs it once accepted.
    SmartSearch,
    /// Summarizes, explains or compares the selected file with the model (Shift+F3).
    AiPreview,
    /// Reverses the newest change on the server: restores deleted items from the server trash,
    /// renames back, removes a new (still empty) folder, restores permissions (Ctrl+Alt+Z).
    Undo,
    /// Lists the logged changes on the server, newest first.
    OperationLog,
    /// Permanently deletes the server trash (asks first).
    EmptyTrash,
    /// Compares the local and the remote folder and synchronizes them after a preview (Ctrl+Shift+C).
    CompareFolders,
    /// Opens the selected file in the editor; a remote file is uploaded again after every save (F4).
    EditFile,
    /// Shows or hides the quick view panel for text, logs and images (Ctrl+Y).
    QuickView,
    /// Renames the selected items by a template or a regular expression, with a preview (Shift+F2).
    BatchRename,
    /// Changes the permissions (chmod) of the active panel's selection; server changes can be undone.
    ChangePermissions,
    /// Measures a server folder; the model explains it and proposes a cleanup plan.
    ServerSpace,
    /// Finds identical files, empty folders and temporary files; the model proposes a plan.
    Duplicates,
    /// Answers "what happened at that time?" from the server logs of a time window.
    LogWindow,
}

/// One upload or download, with whether its destination already exists.
#[derive(Clone, Debug)]
struct PlannedTransfer {
    name: String,
    local_path: PathBuf,
    remote_path: String,
    is_directory: bool,
    remote_size: Option<u64>,
    exists: bool,
    /// Names skipped inside a folder (command bar only).
    exclude: Vec<String>,
}

/// A local item to upload to an exact remote path.
struct UploadCandidate {
    local_path: PathBuf,
    is_directory: bool,
    remote_path: String,
    exclude: Vec<String>,
}

/// A remote item to download to an exact local path.
struct DownloadCandidate {
    remote_path: String,
    is_directory: bool,
    size: Option<u64>,
    local_path: PathBuf,
    exclude: Vec<String>,
}

/// A batch of transfers waiting for overwrite confirmation, bound to the session it was checked against.
#[derive(Clone)]
struct TransferPlan {
    direction: Direction,
    is_move: bool,
    session: Arc<SshSession>,
    items: Vec<PlannedTransfer>,
    mismatched: Vec<String>,
}

impl TransferPlan {
    fn conflicts(&self) -> Vec<&PlannedTransfer> {
        self.items.iter().filter(|i| i.exists).collect()
    }
}

/// A remote file open in the editor (F4).
struct RemoteEditSession {
    file: EditedFile,
    session: Arc<SshSession>,
    /// The running upload and the content hash it carries.
    upload: Option<(Rc<TransferTask>, u64)>,
    /// Checking the server or waiting for the user's answer.
    busy: bool,
    /// The connection changed: no longer watched (the copy stays until the window closes).
    stopped: bool,
}

pub struct CommanderWindow {
    pub window: gtk::ApplicationWindow,
    id: u64,
    local: Rc<LocalPanel>,
    remote: Rc<RemotePanel>,
    queue: Rc<TransferQueue>,
    settings: Rc<Settings>,
    sites: Rc<RefCell<SiteStore>>,
    active: Cell<Side>,
    active_label: gtk::Label,
    hidden: gtk::ToggleButton,
    disconnect: gtk::Button,
    copy_button: gtk::Button,
    move_button: gtk::Button,
    terminal_button: gtk::Button,
    undo_button: gtk::Button,
    quick_view: Rc<QuickView>,
    quick_toggle: gtk::ToggleButton,
    /// Remote files open in the editor (F4), uploaded again when saved.
    edits: RefCell<Vec<Rc<RefCell<RemoteEditSession>>>>,
    edit_polling: Cell<bool>,
    /// Bumped by each finished transfer; the panels reload once the transfers pause.
    reload_generation: Cell<u64>,
    /// Which panels wait for that reload: (local, remote).
    pending_reload: Cell<(bool, bool)>,
    transfers: Rc<TransferView>,
    showing_error: Cell<bool>,
    /// Overwrite questions are asked one plan at a time; later plans wait here.
    asking_overwrite: Cell<bool>,
    pending_plans: RefCell<VecDeque<TransferPlan>>,
}

fn toolbar_button(icon: &str, label: &str, tooltip: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(label)));
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

fn function_button(icon: &str, label: &str, action: &str) -> (gtk::Button, gtk::Label) {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.set_halign(gtk::Align::Center);
    content.append(&gtk::Image::from_icon_name(icon));
    let text = gtk::Label::new(Some(label));
    content.append(&text);
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.set_hexpand(true);
    button.set_action_name(Some(action));
    (button, text)
}

fn set_button_label(button: &gtk::Button, text: &str) {
    if let Some(label) = button.child().and_then(|c| c.last_child()).and_downcast::<gtk::Label>() {
        label.set_text(text);
    }
}

fn separator() -> gtk::Separator {
    let separator = gtk::Separator::new(gtk::Orientation::Vertical);
    separator.set_margin_top(4);
    separator.set_margin_bottom(4);
    separator
}

impl CommanderWindow {
    pub fn new(app: &gtk::Application, settings: Rc<Settings>, sites: Rc<RefCell<SiteStore>>) -> Rc<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Stscp")
            .default_width(1180)
            .default_height(720)
            .build();
        window.set_size_request(900, 560);

        let trash: crate::transfer_queue::TrashFn = Rc::new(trash_with_gio);
        let local_model = LocalPanelModel::new(glib::home_dir(), trash.clone());
        let remote_model = RemotePanelModel::new(Box::new(SshSession::new));
        let queue = TransferQueue::new(settings.get().parallel_transfers as usize, trash);

        // Toolbar
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toolbar.set_margin_top(6);
        toolbar.set_margin_bottom(6);
        toolbar.set_margin_start(8);
        toolbar.set_margin_end(8);
        let up = toolbar_button("go-up-symbolic", "Up", "Go to parent folder (local)");
        let home = toolbar_button("go-home-symbolic", "Home", "Home folder (local)");
        let desktop = toolbar_button("user-desktop-symbolic", "Desktop", "Desktop folder (local)");
        let downloads = toolbar_button("folder-download-symbolic", "Downloads", "Downloads folder (local)");
        let sites_button = toolbar_button("network-server-symbolic", "Sites", "Site Manager (Ctrl+Shift+S)");
        sites_button.set_action_name(Some("win.site-manager"));
        let disconnect = toolbar_button("process-stop-symbolic", "Disconnect", "Disconnect (Ctrl+Shift+D)");
        disconnect.set_action_name(Some("win.disconnect"));
        let undo_button = toolbar_button("edit-undo-symbolic", "Undo", "Undo the last change on the server (Ctrl+Alt+Z)");
        undo_button.set_action_name(Some("win.undo"));
        let hidden = gtk::ToggleButton::new();
        {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&gtk::Image::from_icon_name("view-reveal-symbolic"));
            content.append(&gtk::Label::new(Some("Hidden")));
            hidden.set_child(Some(&content));
        }
        hidden.add_css_class("flat");
        hidden.set_tooltip_text(Some("Show hidden files in active panel (Ctrl+H)"));
        let ask = toolbar_button("system-run-symbolic", "Command", "Describe what to do in your own words (Ctrl+K)");
        ask.set_action_name(Some("win.command-bar"));
        let find = toolbar_button("system-search-symbolic", "Search", "Find files on the server by description (Ctrl+Shift+F)");
        find.set_action_name(Some("win.smart-search"));
        let preview = toolbar_button("dialog-information-symbolic", "AI Preview", "Summarize, explain or compare the selected file (Shift+F3)");
        preview.set_action_name(Some("win.ai-preview"));
        let compare = gtk::Button::from_icon_name("view-dual-symbolic");
        compare.add_css_class("flat");
        compare.set_tooltip_text(Some("Compare & Sync: compare the two folders and synchronize them (Ctrl+Shift+C)"));
        compare.set_action_name(Some("win.compare-folders"));
        let quick_toggle = gtk::ToggleButton::new();
        quick_toggle.set_icon_name("view-paged-symbolic");
        quick_toggle.add_css_class("flat");
        quick_toggle.set_tooltip_text(Some("Show the selected text file, log or image below the panels (Ctrl+Y)"));
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let active_label = gtk::Label::new(None);
        active_label.add_css_class("dim-label");
        let menu = gio::Menu::new();
        menu.append(Some("New Window"), Some("app.new-window"));
        menu.append(Some("Settings"), Some("app.settings"));
        menu.append(Some("Compare & Sync Folders…"), Some("win.compare-folders"));
        menu.append(Some("Rename Items…"), Some("win.batch-rename"));
        menu.append(Some("Permissions…"), Some("win.permissions"));
        menu.append(Some("Quick View"), Some("win.quick-view"));
        let assistant = gio::Menu::new();
        assistant.append(Some("What Takes Space on the Server?…"), Some("win.server-space"));
        assistant.append(Some("Duplicates and Junk…"), Some("win.duplicates"));
        assistant.append(Some("What Happened Then? (Logs)…"), Some("win.log-window"));
        menu.append_submenu(Some("Assistant"), &assistant);
        menu.append(Some("Operation Log"), Some("win.operation-log"));
        menu.append(Some("Empty Server Trash…"), Some("win.empty-trash"));
        menu.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
        menu.append(Some("About Stscp"), Some("app.about"));
        menu.append(Some("Quit"), Some("app.quit"));
        let menu_button = gtk::MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_menu_model(Some(&menu));
        menu_button.add_css_class("flat");
        for widget in [up.upcast_ref::<gtk::Widget>(), home.upcast_ref(), desktop.upcast_ref(), downloads.upcast_ref()] {
            toolbar.append(widget);
        }
        toolbar.append(&separator());
        toolbar.append(&sites_button);
        toolbar.append(&disconnect);
        toolbar.append(&undo_button);
        toolbar.append(&separator());
        toolbar.append(&compare);
        toolbar.append(&hidden);
        toolbar.append(&quick_toggle);
        toolbar.append(&separator());
        toolbar.append(&ask);
        toolbar.append(&find);
        toolbar.append(&preview);
        toolbar.append(&spacer);
        toolbar.append(&active_label);
        toolbar.append(&menu_button);

        // Function bar
        let function_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        function_bar.add_css_class("stscp-function-bar");
        function_bar.set_margin_top(8);
        function_bar.set_margin_bottom(8);
        function_bar.set_margin_start(10);
        function_bar.set_margin_end(10);
        let (view_button, _) = function_button("document-open-symbolic", "F3 View", "win.view");
        let (edit_button, _) = function_button("accessories-text-editor-symbolic", "F4 Edit", "win.edit");
        let (copy_button, _) = function_button("edit-copy-symbolic", "F5 Copy →", "win.copy");
        let (move_button, _) = function_button("go-next-symbolic", "F6 Move →", "win.move");
        let (folder_button, _) = function_button("folder-new-symbolic", "F7 New Folder", "win.new-folder");
        let (rename_button, _) = function_button("document-edit-symbolic", "F2 Rename", "win.rename");
        let (delete_button, _) = function_button("user-trash-symbolic", "F8 Delete", "win.delete");
        let (refresh_button, _) = function_button("view-refresh-symbolic", "Refresh", "win.refresh");
        let (terminal_button, _) = function_button("utilities-terminal-symbolic", "Terminal", "win.terminal");
        for button in [&view_button, &edit_button, &copy_button, &move_button, &folder_button, &rename_button, &delete_button,
                       &refresh_button, &terminal_button] {
            function_bar.append(button);
        }

        // Placeholders until the panels exist; they need callbacks into `Self`.
        let this: Rc<RefCell<Option<Rc<Self>>>> = Rc::new(RefCell::new(None));
        let with = {
            let this = this.clone();
            move |f: Box<dyn Fn(&Rc<Self>)>| {
                let this = this.clone();
                move || {
                    if let Some(window) = this.borrow().as_ref() {
                        f(window);
                    }
                }
            }
        };

        let local = LocalPanel::new(
            local_model.clone(),
            PanelHooks {
                activate: Box::new(with(Box::new(|w| w.set_active(Side::Local)))),
                transfer: {
                    let this = this.clone();
                    Box::new(move |items, is_move| {
                        if let Some(w) = this.borrow().as_ref() {
                            w.upload_entries(
                                items
                                    .into_iter()
                                    .map(|i| LocalEntry { path: i.path.to_string_lossy().into_owned(), is_directory: i.is_directory })
                                    .collect(),
                                is_move,
                            );
                        }
                    })
                },
            },
            {
                let this = this.clone();
                move |payload: RemotePayload| {
                    let Some(w) = this.borrow().clone() else { return false };
                    // Remote paths are only meaningful for the connection they were dragged from.
                    if payload.window_id != w.id
                        || !w.remote.model.is_connected()
                        || payload.connection_token != w.remote.model.connection_token()
                    {
                        return false;
                    }
                    w.download_entries(payload.entries, false);
                    true
                }
            },
        );
        let remote = RemotePanel::new(
            remote_model.clone(),
            id,
            PanelHooks {
                activate: Box::new(with(Box::new(|w| w.set_active(Side::Remote)))),
                transfer: {
                    let this = this.clone();
                    Box::new(move |items, is_move| {
                        if let Some(w) = this.borrow().as_ref() {
                            w.download_entries(
                                items
                                    .into_iter()
                                    .map(|i| RemoteEntry { path: i.path, is_directory: i.is_directory, size: i.size })
                                    .collect(),
                                is_move,
                            );
                        }
                    })
                },
            },
            with(Box::new(|w| w.perform(Action::SiteManager))),
            {
                let this = this.clone();
                move |entries| {
                    if let Some(w) = this.borrow().as_ref() {
                        w.upload_entries(entries, false);
                    }
                }
            },
        );
        let transfers = TransferView::new(queue.clone());

        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_start_child(Some(&local.widget));
        paned.set_end_child(Some(&remote.widget));
        paned.set_resize_start_child(true);
        paned.set_resize_end_child(true);
        paned.set_shrink_start_child(false);
        paned.set_shrink_end_child(false);
        paned.set_vexpand(true);
        paned.set_position(590);
        let quick_view = QuickView::new();
        quick_view.widget.set_visible(false);
        let split = gtk::Paned::new(gtk::Orientation::Vertical);
        split.set_start_child(Some(&paned));
        split.set_end_child(Some(&quick_view.widget));
        split.set_resize_end_child(false);
        split.set_shrink_end_child(false);
        split.set_vexpand(true);
        quick_view.widget.set_size_request(-1, 200);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&toolbar);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&split);
        root.append(&transfers.widget);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&function_bar);
        window.set_child(Some(&root));

        let commander = Rc::new(Self {
            window,
            id,
            local,
            remote,
            queue,
            settings: settings.clone(),
            sites,
            active: Cell::new(Side::Local),
            active_label,
            hidden,
            disconnect,
            copy_button,
            move_button,
            terminal_button,
            undo_button,
            quick_view,
            quick_toggle,
            edits: RefCell::new(Vec::new()),
            edit_polling: Cell::new(false),
            reload_generation: Cell::new(0),
            pending_reload: Cell::new((false, false)),
            transfers: transfers.clone(),
            showing_error: Cell::new(false),
            asking_overwrite: Cell::new(false),
            pending_plans: RefCell::new(VecDeque::new()),
        });
        *this.borrow_mut() = Some(commander.clone());
        // Break the cycle when the window goes away.
        {
            let this = this.clone();
            commander.window.connect_destroy(move |_| {
                this.borrow_mut().take();
            });
        }

        {
            let model = local_model.clone();
            up.connect_clicked(move |_| model.go_parent());
        }
        {
            let model = local_model.clone();
            home.connect_clicked(move |_| model.go_home());
        }
        {
            let model = local_model.clone();
            desktop.connect_clicked(move |_| model.go_special(glib::UserDirectory::Desktop, "Desktop"));
        }
        {
            let model = local_model.clone();
            downloads.connect_clicked(move |_| model.go_special(glib::UserDirectory::Downloads, "Downloads"));
        }
        {
            let weak = Rc::downgrade(&commander);
            commander.hidden.connect_toggled(move |button| {
                let Some(w) = weak.upgrade() else { return };
                let show = button.is_active();
                match w.active.get() {
                    Side::Local if w.local.model.show_hidden.get() != show => {
                        w.local.model.show_hidden.set(show);
                        w.local.model.reload();
                    }
                    Side::Remote if w.remote.model.show_hidden.get() != show => {
                        w.remote.model.show_hidden.set(show);
                        let model = w.remote.model.clone();
                        glib::spawn_future_local(async move {
                            model.reload().await;
                        });
                    }
                    _ => {}
                }
            });
        }
        {
            let weak = Rc::downgrade(&commander);
            local_model.connect_changed(move || {
                if let Some(w) = weak.upgrade() {
                    w.update_quick_view();
                    w.show_pending_errors();
                }
            });
        }
        {
            let weak = Rc::downgrade(&commander);
            remote_model.connect_changed(move || {
                if let Some(w) = weak.upgrade() {
                    w.update_chrome();
                    w.update_quick_view();
                    w.show_pending_errors();
                }
            });
        }
        {
            let weak = Rc::downgrade(&commander);
            settings.connect_changed(move |prefs| {
                if let Some(w) = weak.upgrade() {
                    w.queue.set_max_concurrent(prefs.parallel_transfers as usize);
                }
            });
        }
        // Closing the window must not leave the SSH ControlMaster running in the background.
        {
            let model = remote_model.clone();
            commander.window.connect_close_request(move |_| {
                model.disconnect_now();
                glib::Propagation::Proceed
            });
        }

        {
            let weak = Rc::downgrade(&commander);
            commander.remote.set_explain_handler(move |message| {
                if let Some(w) = weak.upgrade() {
                    w.explain("Connection failed", message, || {});
                }
            });
        }
        {
            let weak = Rc::downgrade(&commander);
            commander.transfers.set_explain_handler(move |message| {
                if let Some(w) = weak.upgrade() {
                    w.explain("Transfer failed", message, || {});
                }
            });
        }

        {
            let weak = Rc::downgrade(&commander);
            commander.quick_toggle.connect_toggled(move |button| {
                let Some(w) = weak.upgrade() else { return };
                w.quick_view.widget.set_visible(button.is_active());
                w.quick_view.reset();
                w.update_quick_view();
            });
        }
        // Edited copies live in private temporary folders; the editor may still show them.
        {
            let weak = Rc::downgrade(&commander);
            commander.window.connect_close_request(move |_| {
                if let Some(w) = weak.upgrade() {
                    for edit in w.edits.borrow_mut().drain(..) {
                        edit.borrow().file.remove_copy();
                    }
                }
                glib::Propagation::Proceed
            });
        }

        commander.install_actions();
        commander.set_active(Side::Local);
        commander.update_chrome();
        commander.window.present();
        commander.local.focus_list();
        commander
    }

    fn install_actions(self: &Rc<Self>) {
        let actions: [(&str, Action); 27] = [
            ("permissions", Action::ChangePermissions),
            ("compare-folders", Action::CompareFolders),
            ("edit", Action::EditFile),
            ("quick-view", Action::QuickView),
            ("batch-rename", Action::BatchRename),
            ("undo", Action::Undo),
            ("operation-log", Action::OperationLog),
            ("empty-trash", Action::EmptyTrash),
            ("command-bar", Action::CommandBar),
            ("smart-search", Action::SmartSearch),
            ("ai-preview", Action::AiPreview),
            ("server-space", Action::ServerSpace),
            ("duplicates", Action::Duplicates),
            ("log-window", Action::LogWindow),
            ("copy", Action::Copy),
            ("move", Action::Move),
            ("rename", Action::Rename),
            ("delete", Action::Delete),
            ("new-folder", Action::NewFolder),
            ("refresh", Action::Refresh),
            ("terminal", Action::OpenTerminal),
            ("view", Action::ViewFile),
            ("site-manager", Action::SiteManager),
            ("disconnect", Action::Disconnect),
            ("toggle-hidden", Action::ToggleHidden),
            ("focus-local", Action::FocusLocal),
            ("focus-remote", Action::FocusRemote),
        ];
        for (name, action) in actions {
            let simple = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            simple.connect_activate(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.perform(action);
                }
            });
            self.window.add_action(&simple);
        }
        let shortcuts = gio::SimpleAction::new("shortcuts", None);
        let window = self.window.clone();
        shortcuts.connect_activate(move |_, _| show_shortcuts(&window));
        self.window.add_action(&shortcuts);
    }

    fn set_active(&self, side: Side) {
        self.active.set(side);
        self.local.set_active(side == Side::Local);
        self.remote.set_active(side == Side::Remote);
        self.update_chrome();
        self.update_quick_view();
    }

    /// Labels and buttons that follow the active panel and the connection.
    fn update_chrome(&self) {
        let local = self.active.get() == Side::Local;
        self.active_label.set_text(if local { "Active: local panel" } else { "Active: remote panel" });
        set_button_label(&self.copy_button, if local { "F5 Copy →" } else { "F5 ← Copy" });
        set_button_label(&self.move_button, if local { "F6 Move →" } else { "F6 ← Move" });
        set_button_label(&self.terminal_button, if local { "Terminal" } else { "SSH Terminal" });
        self.disconnect.set_visible(self.remote.model.is_connected());
        self.update_undo_button();
        let show_hidden =
            if local { self.local.model.show_hidden.get() } else { self.remote.model.show_hidden.get() };
        if self.hidden.is_active() != show_hidden {
            self.hidden.set_active(show_hidden);
        }
    }

    /// Undo is available while connected and the log has an entry; the tooltip names it.
    fn update_undo_button(&self) {
        let model = &self.remote.model;
        let enabled = model.can_undo();
        if let Some(action) = self.window.lookup_action("undo").and_downcast::<gio::SimpleAction>() {
            action.set_enabled(enabled);
        }
        let tooltip = match model.journal.borrow().last() {
            Some(entry) if enabled => format!("Undo “{}” (Ctrl+Alt+Z)", entry.title),
            _ => "Undo the last change on the server (Ctrl+Alt+Z)".to_string(),
        };
        self.undo_button.set_tooltip_text(Some(&tooltip));
    }

    fn show_operation_log(self: &Rc<Self>) {
        let model = self.remote.model.clone();
        let text = {
            let journal = model.journal.borrow();
            if journal.entries().is_empty() {
                "No changes on the server yet. Deletes, renames, new folders and permission changes appear here, also those from \
                 Ctrl+K plans and search results. Deleted items go to ~/.stscp-trash on the server."
                    .to_string()
            } else {
                journal
                    .entries()
                    .iter()
                    .rev()
                    .map(|entry| {
                        let details = entry.details();
                        let mut lines: Vec<String> = details.iter().take(5).map(|d| format!("    {d}")).collect();
                        if details.len() > 5 {
                            lines.push(format!("    …and {} more", details.len() - 5));
                        }
                        format!("{}  {}\n{}", entry.time, entry.title, lines.join("\n"))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };
        let can_undo = model.can_undo();
        let mut buttons = vec![("Close", ButtonStyle::Cancel)];
        if model.is_connected() {
            buttons.insert(0, ("Empty Server Trash…", ButtonStyle::Destructive));
        }
        if can_undo {
            buttons.push(("Undo Newest", ButtonStyle::Suggested));
        }
        let labels: Vec<&'static str> = buttons.iter().map(|b| b.0).collect();
        let weak = Rc::downgrade(self);
        dialogs::choose(&self.window, "Operation Log", &text, &buttons, move |choice| {
            let (Some(w), Some(index)) = (weak.upgrade(), choice) else { return };
            match labels[index] {
                "Undo Newest" => w.perform(Action::Undo),
                "Empty Server Trash…" => w.confirm_empty_trash(),
                _ => {}
            }
        });
    }

    fn confirm_empty_trash(self: &Rc<Self>) {
        if !self.remote.model.is_connected() {
            dialogs::message(&self.window, "Empty Server Trash", "Connect to a site first.");
            return;
        }
        let weak = Rc::downgrade(self);
        dialogs::choose(
            &self.window,
            "Empty the server trash?",
            &format!(
                "Everything in ~/{} on this server is deleted for good, and deletes in the operation log can no \
                 longer be undone.",
                crate::ssh::TRASH_FOLDER
            ),
            &[("Cancel", ButtonStyle::Cancel), ("Empty Trash", ButtonStyle::Destructive)],
            move |choice| {
                let (Some(w), Some(_)) = (weak.upgrade(), choice) else { return };
                let model = w.remote.model.clone();
                glib::spawn_future_local(async move { model.empty_trash().await });
            },
        );
    }

    /// One alert at a time; errors raised meanwhile wait for the next change notification.
    fn show_pending_errors(self: &Rc<Self>) {
        if self.showing_error.get() {
            return;
        }
        let (title, message) = if let Some(message) = self.local.model.error.borrow_mut().take() {
            ("Local file operation failed", message)
        } else if let Some(message) = self.remote.model.error.borrow_mut().take() {
            ("Remote operation failed", message)
        } else {
            return;
        };
        self.showing_error.set(true);
        let weak = Rc::downgrade(self);
        let buttons = [("Explain", ButtonStyle::Normal), ("OK", ButtonStyle::Suggested)];
        dialogs::choose(&self.window, title, &message.clone(), &buttons, move |choice| {
            let Some(w) = weak.upgrade() else { return };
            let resume = {
                let weak = Rc::downgrade(&w);
                move || {
                    if let Some(w) = weak.upgrade() {
                        w.showing_error.set(false);
                        w.show_pending_errors();
                    }
                }
            };
            if choice == Some(0) {
                // The next error waits until the explanation is closed.
                w.explain(title, message.clone(), resume);
            } else {
                resume();
            }
        });
    }

    /// Opens the Explain window; remote failures carry the site (never its password).
    fn explain(self: &Rc<Self>, title: &str, message: String, on_close: impl Fn() + 'static) {
        let profile = self.remote.model.profile.borrow().clone();
        let site = if title.starts_with("Local") { None } else { profile.as_ref().map(error_help::site_summary) };
        // The message may go to a model, so excluded paths in it are hidden (in the window too).
        let local_home = glib::home_dir().to_string_lossy().into_owned();
        let remote_home = self.remote.model.home.borrow().clone();
        let homes: Vec<&str> = std::iter::once(local_home.as_str()).chain(remote_home.as_deref()).collect();
        let message = self.ai_exclusions().redact(&message, &homes);
        let report = ErrorReport { title: title.to_string(), message, site };
        let model = crate::llm::from_settings(&self.settings.get()).ok();
        explain::show(&self.window, report, profile.map(|p| p.host), model, on_close);
    }

    /// Settings > Never send to the AI.
    fn ai_exclusions(&self) -> AiExclusions {
        AiExclusions::new(&self.settings.get().ai_exclusions)
    }

    fn local_error(&self, message: String) {
        *self.local.model.error.borrow_mut() = Some(message);
        self.local.model.notify();
    }

    fn remote_error(&self, message: String) {
        *self.remote.model.error.borrow_mut() = Some(message);
        self.remote.model.notify();
    }

    pub fn perform(self: &Rc<Self>, action: Action) {
        match action {
            Action::Copy | Action::Move => {
                let is_move = action == Action::Move;
                match self.active.get() {
                    Side::Local => {
                        let entries = self
                            .local
                            .model
                            .selected_items()
                            .into_iter()
                            .map(|i| LocalEntry { path: i.path.to_string_lossy().into_owned(), is_directory: i.is_directory })
                            .collect();
                        self.upload_entries(entries, is_move);
                    }
                    Side::Remote => {
                        let entries = self
                            .remote
                            .model
                            .selected_items()
                            .into_iter()
                            .map(|i| RemoteEntry { path: i.path, is_directory: i.is_directory, size: i.size })
                            .collect();
                        self.download_entries(entries, is_move);
                    }
                }
            }
            Action::Rename => self.rename_active_selection(),
            Action::Delete => self.confirm_delete(),
            Action::NewFolder => self.new_folder_in_active_panel(),
            Action::Refresh => match self.active.get() {
                Side::Local => {
                    self.local.model.reload();
                }
                Side::Remote => {
                    let model = self.remote.model.clone();
                    glib::spawn_future_local(async move {
                        model.refresh().await;
                    });
                }
            },
            Action::OpenTerminal => self.open_terminal_for_active_panel(),
            Action::ViewFile => self.view_selected_file(),
            Action::SiteManager => {
                let weak = Rc::downgrade(self);
                site_manager::show(&self.window, self.sites.clone(), move |profile, password| {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_active(Side::Remote);
                    let model = w.remote.model.clone();
                    glib::spawn_future_local(async move { model.connect(profile, password).await });
                });
            }
            Action::Disconnect => {
                let model = self.remote.model.clone();
                glib::spawn_future_local(async move { model.disconnect().await });
            }
            Action::ToggleHidden => self.hidden.set_active(!self.hidden.is_active()),
            Action::FocusLocal => {
                self.set_active(Side::Local);
                self.local.focus_list();
            }
            Action::FocusRemote => {
                self.set_active(Side::Remote);
                self.remote.focus_list();
            }
            Action::CommandBar => self.show_command_bar(),
            Action::SmartSearch => self.show_smart_search(),
            Action::AiPreview => self.show_ai_preview(),
            Action::Undo => {
                let model = self.remote.model.clone();
                glib::spawn_future_local(async move { model.undo_last().await });
            }
            Action::OperationLog => self.show_operation_log(),
            Action::EmptyTrash => self.confirm_empty_trash(),
            Action::CompareFolders => self.show_compare_folders(),
            Action::EditFile => self.edit_selected_file(),
            Action::QuickView => self.quick_toggle.set_active(!self.quick_toggle.is_active()),
            Action::BatchRename => self.show_batch_rename(),
            Action::ChangePermissions => self.show_permissions(),
            Action::ServerSpace => self.show_cleanup(crate::cleanup::Mode::Space),
            Action::Duplicates => self.show_cleanup(crate::cleanup::Mode::Duplicates),
            Action::LogWindow => self.show_log_window(),
        }
    }

    // MARK: - Command bar

    fn show_command_bar(self: &Rc<Self>) {
        let session = self.remote.model.session();
        let connected = self.remote.model.is_connected();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            // The remote home lets Claude resolve "~"; the panel folder stands in if it is unknown.
            let home = if connected {
                let probe = session.clone();
                blocking(move || probe.remote_home_directory()).await.ok()
            } else {
                None
            };
            let Some(w) = weak.upgrade() else { return };
            if !Arc::ptr_eq(&session, &w.remote.model.session()) {
                return;
            }
            let context = w.agent_context(home);
            let workspace = Arc::new(LiveWorkspace { session: connected.then(|| session.clone()) });
            let settings_parent = w.window.clone();
            let settings = w.settings.clone();
            let weak = Rc::downgrade(&w);
            command_bar::show(
                &w.window,
                crate::llm::from_settings(&settings.get()),
                context,
                workspace,
                move || show_settings(&settings_parent, settings.clone()),
                move |items| {
                    if let Some(w) = weak.upgrade() {
                        w.run_plan(items, session.clone());
                    }
                },
            );
        });
    }

    // MARK: - Smart search and AI preview

    fn show_smart_search(self: &Rc<Self>) {
        if !self.remote.model.is_connected() {
            dialogs::message(&self.window, "Smart Search", "Connect to a server first: smart search looks for files on the server.");
            return;
        }
        let session = self.remote.model.session();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let probe = session.clone();
            let home = blocking(move || probe.remote_home_directory()).await.ok();
            let Some(w) = weak.upgrade() else { return };
            if !Arc::ptr_eq(&session, &w.remote.model.session()) || !w.remote.model.is_connected() {
                return;
            }
            let folder = w.remote.model.current_path();
            if w.ai_exclusions().excludes(&folder, home.as_deref()) {
                dialogs::message(
                    &w.window,
                    "Smart Search",
                    "This folder is on the AI exclusion list in Settings, so it is not described to the model. \
                     Open another folder first.",
                );
                return;
            }
            let now = glib::DateTime::now_local().ok();
            let context = SearchContext {
                now: now
                    .as_ref()
                    .and_then(|d| d.format("%Y-%m-%d %H:%M (%A, UTC%:z)").ok())
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                now_epoch: now.as_ref().map(|d| d.to_unix()).unwrap_or_default(),
                utc_offset_minutes: now.as_ref().map(|d| (d.utc_offset().as_seconds() / 60) as i32).unwrap_or_default(),
                language: claude::user_language(),
                site: w.remote.model.profile.borrow().as_ref().map(|p| p.subtitle()).unwrap_or_default(),
                home: home.unwrap_or_else(|| folder.clone()),
                folder,
            };
            let (settings_parent, settings) = (w.window.clone(), w.settings.clone());
            let weak = Rc::downgrade(&w);
            smart_search::show(
                &w.window,
                crate::llm::from_settings(&w.settings.get()),
                context,
                move || show_settings(&settings_parent, settings.clone()),
                move |plan, request| {
                    let Some(w) = weak.upgrade() else { return };
                    if !Arc::ptr_eq(&session, &w.remote.model.session()) || !w.remote.model.is_connected() {
                        w.remote_error("The connection changed after the search was prepared. Nothing was searched.".into());
                        return;
                    }
                    w.set_active(Side::Remote);
                    let model = w.remote.model.clone();
                    glib::spawn_future_local(async move {
                        model.run_search(plan.query, format!("“{request}”"), crate::smart_search::RESULT_LIMIT).await;
                    });
                    w.remote.focus_list();
                },
            );
        });
    }

    fn search_context(&self, home: String, folder: String) -> SearchContext {
        let now = glib::DateTime::now_local().ok();
        SearchContext {
            now: now
                .as_ref()
                .and_then(|d| d.format("%Y-%m-%d %H:%M (%A, UTC%:z)").ok())
                .map(|s| s.to_string())
                .unwrap_or_default(),
            now_epoch: now.as_ref().map(|d| d.to_unix()).unwrap_or_default(),
            utc_offset_minutes: now.as_ref().map(|d| (d.utc_offset().as_seconds() / 60) as i32).unwrap_or_default(),
            language: claude::user_language(),
            site: self.remote.model.profile.borrow().as_ref().map(|p| p.subtitle()).unwrap_or_default(),
            home,
            folder,
        }
    }

    /// The connected session and the server's home folder, or a message when not connected.
    fn with_server(self: &Rc<Self>, title: &'static str, then: impl FnOnce(&Rc<Self>, Arc<SshSession>, String) + 'static) {
        if !self.remote.model.is_connected() {
            dialogs::message(&self.window, title, "Connect to a server first.");
            return;
        }
        let session = self.remote.model.session();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let probe = session.clone();
            let home = blocking(move || probe.remote_home_directory()).await.ok();
            let Some(w) = weak.upgrade() else { return };
            if !Arc::ptr_eq(&session, &w.remote.model.session()) || !w.remote.model.is_connected() {
                return;
            }
            let folder = w.remote.model.current_path();
            then(&w, session, home.unwrap_or(folder));
        });
    }

    /// "What takes space?" and "Duplicates and junk": approved items go to the server trash.
    fn show_cleanup(self: &Rc<Self>, mode: crate::cleanup::Mode) {
        let title = match mode {
            crate::cleanup::Mode::Space => "What Takes Space?",
            crate::cleanup::Mode::Duplicates => "Duplicates and Junk",
        };
        self.with_server(title, move |w, session, home| {
            let utc_offset_minutes = w.search_context(String::new(), String::new()).utc_offset_minutes;
            let context = crate::ui::cleanup::CleanupContext {
                folder: w.remote.model.current_path(),
                home: Some(home),
                utc_offset_minutes,
                exclusions: w.ai_exclusions(),
            };
            let weak = Rc::downgrade(w);
            let checked = session.clone();
            crate::ui::cleanup::show(&w.window, mode, crate::llm::from_settings(&w.settings.get()), session, context, move |paths, title| {
                let Some(w) = weak.upgrade() else { return };
                if !Arc::ptr_eq(&checked, &w.remote.model.session()) || !w.remote.model.is_connected() {
                    w.remote_error("The connection changed after the scan. Nothing was deleted.".into());
                    return;
                }
                let (model, session) = (w.remote.model.clone(), checked.clone());
                glib::spawn_future_local(async move {
                    let errors = model.trash_paths(&session, paths, title).await;
                    model.reload().await;
                    if !errors.is_empty() {
                        model.set_error(errors.join("\n"));
                    }
                });
            });
        });
    }

    fn show_log_window(self: &Rc<Self>) {
        self.with_server("What Happened Then?", |w, session, home| {
            let context = w.search_context(home, w.remote.model.current_path());
            let (settings_parent, settings) = (w.window.clone(), w.settings.clone());
            crate::ui::log_window::show(
                &w.window,
                crate::llm::from_settings(&w.settings.get()),
                context,
                session,
                w.ai_exclusions(),
                move || show_settings(&settings_parent, settings.clone()),
            );
        });
    }

    /// Compare uses the file selected in the other panel, or one with the same name in its folder.
    fn show_ai_preview(self: &Rc<Self>) {
        let connected = self.remote.model.is_connected();
        let session = self.remote.model.session();
        // Several selected files: questions about all of them together.
        let many: Vec<PreviewFile> = match self.active.get() {
            Side::Local => self
                .local
                .model
                .selected_items()
                .into_iter()
                .filter(|i| !i.is_directory)
                .map(|i| PreviewFile::Local(i.path))
                .collect(),
            Side::Remote if connected => self
                .remote
                .model
                .selected_items()
                .into_iter()
                .filter(|i| !i.is_directory)
                .map(|i| PreviewFile::Remote { session: session.clone(), path: i.path })
                .collect(),
            Side::Remote => Vec::new(),
        };
        if many.len() > 1 {
            let (allowed, refused): (Vec<PreviewFile>, Vec<PreviewFile>) =
                many.into_iter().partition(|f| !self.preview_excluded(f));
            if allowed.len() > crate::ai_preview::MAX_FILES {
                dialogs::message(
                    &self.window,
                    "AI Preview",
                    &format!("Select at most {} files to ask about them together.", crate::ai_preview::MAX_FILES),
                );
                return;
            }
            if allowed.len() < 2 {
                dialogs::message(
                    &self.window,
                    "AI Preview",
                    "The selected files are on the AI exclusion list in Settings, so Stscp does not send them to the model.",
                );
                return;
            }
            let left_out: Vec<String> = refused.iter().map(PreviewFile::name).collect();
            let (settings_parent, settings) = (self.window.clone(), self.settings.clone());
            ai_preview::show(
                &self.window,
                crate::llm::from_settings(&self.settings.get()),
                ai_preview::Mode::Many { files: allowed, left_out },
                move || show_settings(&settings_parent, settings.clone()),
                || {},
            );
            return;
        }
        let single_file = |items: Vec<RemoteFileItem>| -> Option<String> {
            match items.as_slice() {
                [item] if !item.is_directory => Some(item.path.clone()),
                _ => None,
            }
        };
        let (file, counterpart) = match self.active.get() {
            Side::Local => {
                let Some(item) = self.local.model.selected_items().into_iter().find(|i| !i.is_directory) else {
                    dialogs::message(&self.window, "AI Preview", "Select a file first.");
                    return;
                };
                let counterpart = connected
                    .then(|| {
                        single_file(self.remote.model.selected_items()).or_else(|| {
                            self.remote
                                .model
                                .items
                                .borrow()
                                .iter()
                                .find(|i| !i.is_directory && i.name == item.name)
                                .map(|i| i.path.clone())
                        })
                    })
                    .flatten()
                    .map(|path| PreviewFile::Remote { session: session.clone(), path });
                (PreviewFile::Local(item.path), counterpart)
            }
            Side::Remote => {
                let selected = self.remote.model.selected_items().into_iter().find(|i| !i.is_directory);
                let Some(item) = selected.filter(|_| connected) else {
                    dialogs::message(&self.window, "AI Preview", "Select a file first.");
                    return;
                };
                let local = self.local.model.selected_items();
                let counterpart = match local.as_slice() {
                    [only] if !only.is_directory => Some(only.path.clone()),
                    _ => Some(self.local.model.current().join(remote_path::name(&item.path))).filter(|p| p.is_file()),
                };
                (PreviewFile::Remote { session: session.clone(), path: item.path }, counterpart.map(PreviewFile::Local))
            }
        };
        // Excluded files are never read for the model; an excluded counterpart is just not offered.
        if self.preview_excluded(&file) {
            dialogs::message(
                &self.window,
                "AI Preview",
                &format!(
                    "{} is on the AI exclusion list in Settings, so Stscp does not send it to the model.",
                    file.name()
                ),
            );
            return;
        }
        let counterpart = counterpart.filter(|c| !self.preview_excluded(c));
        let (settings_parent, settings) = (self.window.clone(), self.settings.clone());
        ai_preview::show(
            &self.window,
            crate::llm::from_settings(&self.settings.get()),
            ai_preview::Mode::Single { file, counterpart },
            move || show_settings(&settings_parent, settings.clone()),
            || {},
        );
    }

    /// Whether a file is on the AI exclusion list (home of its own side).
    fn preview_excluded(&self, file: &PreviewFile) -> bool {
        let exclusions = self.ai_exclusions();
        match file {
            PreviewFile::Local(path) => {
                exclusions.excludes(&path.to_string_lossy(), Some(&glib::home_dir().to_string_lossy()))
            }
            PreviewFile::Remote { path, .. } => exclusions.excludes(path, self.remote.model.home.borrow().as_deref()),
        }
    }

    fn agent_context(&self, remote_home: Option<String>) -> AgentContext {
        let now = glib::DateTime::now_local()
            .ok()
            .and_then(|d| d.format("%Y-%m-%d %H:%M (%A, UTC%:z)").ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let places = [
            ("Desktop", glib::UserDirectory::Desktop),
            ("Documents", glib::UserDirectory::Documents),
            ("Downloads", glib::UserDirectory::Downloads),
            ("Pictures", glib::UserDirectory::Pictures),
            ("Music", glib::UserDirectory::Music),
            ("Videos", glib::UserDirectory::Videos),
        ];
        let local_places = places
            .into_iter()
            .filter_map(|(name, dir)| glib::user_special_dir(dir).map(|p| (name.to_string(), p.to_string_lossy().into_owned())))
            .collect();
        let remote = self.remote.model.is_connected().then(|| {
            let folder = self.remote.model.current_path();
            RemoteContext {
                site: self.remote.model.profile.borrow().as_ref().map(|p| p.subtitle()).unwrap_or_default(),
                home: remote_home.unwrap_or_else(|| folder.clone()),
                folder,
                selection: self.remote.model.selected_items().into_iter().map(|i| i.path).collect(),
            }
        });
        AgentContext {
            now,
            language: claude::user_language(),
            local_home: glib::home_dir().to_string_lossy().into_owned(),
            local_places,
            local_folder: self.local.model.current().to_string_lossy().into_owned(),
            local_selection: self
                .local
                .model
                .selected_items()
                .into_iter()
                .map(|i| i.path.to_string_lossy().into_owned())
                .collect(),
            remote,
            active: match self.active.get() {
                Side::Local => command_agent::Side::Local,
                Side::Remote => command_agent::Side::Remote,
            },
            exclusions: self.ai_exclusions(),
        }
    }

    /// Runs the approved actions: deletions at once, transfers through the queue (and its
    /// overwrite question). Missing destination folders are created first.
    fn run_plan(self: &Rc<Self>, items: Vec<PlanItem>, session: Arc<SshSession>) {
        let needs_server = items.iter().any(|i| i.kind != ActionKind::DeleteLocal);
        if needs_server && (!Arc::ptr_eq(&session, &self.remote.model.session()) || !self.remote.model.is_connected()) {
            self.remote_error("The connection changed after the plan was made. Nothing was done.".into());
            return;
        }
        let mut trash_errors = Vec::new();
        let mut trashed = false;
        for item in items.iter().filter(|i| i.kind == ActionKind::DeleteLocal) {
            match trash_with_gio(std::path::Path::new(&item.source)) {
                Ok(()) => trashed = true,
                Err(error) => trash_errors.push(format!("{}: {error}", item.source)),
            }
        }
        if trashed {
            self.local.model.reload();
        }
        if !trash_errors.is_empty() {
            self.local_error(format!("Cannot move to the Trash:\n{}", trash_errors.join("\n")));
        }

        let mut downloads: [Vec<DownloadCandidate>; 2] = [Vec::new(), Vec::new()];
        let mut folder_errors = Vec::new();
        for item in items.iter().filter(|i| i.kind == ActionKind::Download) {
            let (Some(folder), Some(destination)) = (&item.destination_folder, &item.destination) else { continue };
            if let Err(error) = std::fs::create_dir_all(folder) {
                folder_errors.push(format!("{folder}: {error}"));
                continue;
            }
            downloads[item.is_move as usize].push(DownloadCandidate {
                remote_path: item.source.clone(),
                is_directory: item.is_directory,
                size: item.size,
                local_path: PathBuf::from(destination),
                exclude: item.exclude.clone(),
            });
        }
        if !folder_errors.is_empty() {
            self.local_error(format!("Cannot create the destination folder:\n{}", folder_errors.join("\n")));
        }
        for (is_move, candidates) in downloads.into_iter().enumerate() {
            self.download_to(candidates, is_move == 1);
        }

        let remote_deletes: Vec<PlanItem> = items.iter().filter(|i| i.kind == ActionKind::DeleteRemote).cloned().collect();
        let uploads: Vec<PlanItem> = items.into_iter().filter(|i| i.kind == ActionKind::Upload).collect();
        if remote_deletes.is_empty() && uploads.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut errors = Vec::new();
            // Plan deletes go to the server trash as one Undo step.
            if !remote_deletes.is_empty() {
                let Some(w) = weak.upgrade() else { return };
                let model = w.remote.model.clone();
                drop(w);
                let title = match remote_deletes.as_slice() {
                    [one] => format!("Plan: {}", one.title()),
                    _ => format!("Plan: Move {} items to the server trash", remote_deletes.len()),
                };
                let paths = remote_deletes.iter().map(|i| i.source.clone()).collect();
                errors.extend(model.trash_paths(&session, paths, title).await);
            }
            let mut folders: Vec<String> = uploads.iter().filter_map(|i| i.destination_folder.clone()).collect();
            folders.sort();
            folders.dedup();
            let mut failed_folders = Vec::new();
            for folder in folders {
                let (probe, path) = (session.clone(), folder.clone());
                if let Err(error) = blocking(move || probe.make_directory(&path)).await {
                    errors.push(error.to_string());
                    failed_folders.push(folder);
                }
            }
            let Some(w) = weak.upgrade() else { return };
            if !Arc::ptr_eq(&session, &w.remote.model.session()) {
                return;
            }
            if !remote_deletes.is_empty() {
                let model = w.remote.model.clone();
                glib::spawn_future_local(async move {
                    model.reload().await;
                });
            }
            if !errors.is_empty() {
                w.remote_error(errors.join("\n"));
            }
            let mut batches: [Vec<UploadCandidate>; 2] = [Vec::new(), Vec::new()];
            for item in uploads {
                if item.destination_folder.as_ref().is_some_and(|f| failed_folders.contains(f)) {
                    continue;
                }
                let Some(destination) = item.destination else { continue };
                batches[item.is_move as usize].push(UploadCandidate {
                    local_path: PathBuf::from(&item.source),
                    is_directory: item.is_directory,
                    remote_path: destination,
                    exclude: item.exclude,
                });
            }
            for (is_move, candidates) in batches.into_iter().enumerate() {
                w.upload_to(candidates, is_move == 1);
            }
        });
    }

    // MARK: - Quick view

    /// Shows the active panel's first selected item in the quick view (when it is open).
    fn update_quick_view(&self) {
        if !self.quick_view.widget.is_visible() {
            return;
        }
        let (target, stamp) = match self.active.get() {
            Side::Local => match self.local.model.selected_items().into_iter().next() {
                Some(item) => (
                    Target::Local { path: item.path.clone(), is_directory: item.is_directory },
                    format!("{:?}{:?}", item.size, item.modified),
                ),
                None => (Target::Nothing, String::new()),
            },
            Side::Remote => match self.remote.model.selected_items().into_iter().next() {
                Some(item) if self.remote.model.is_connected() => (
                    Target::Remote {
                        session: self.remote.model.session(),
                        path: item.path.clone(),
                        is_directory: item.is_directory,
                        size: item.size,
                    },
                    format!("{:?}{}", item.size, item.modified_raw),
                ),
                _ => (Target::Nothing, String::new()),
            },
        };
        self.quick_view.show(target, &stamp);
    }

    // MARK: - Compare & Sync

    fn show_compare_folders(self: &Rc<Self>) {
        if !self.remote.model.is_connected() {
            dialogs::message(&self.window, "Compare & Sync", "Connect to a site first: the local folder is compared with the remote one.");
            return;
        }
        let weak = Rc::downgrade(self);
        sync_window::show(
            &self.window,
            self.local.model.current(),
            self.remote.model.current_path(),
            self.remote.model.session(),
            move |run| {
                if let Some(w) = weak.upgrade() {
                    w.run_sync(run);
                }
            },
        );
    }

    /// Runs an approved synchronization: local deletes to the Trash, remote deletes to the server
    /// trash (one Undo step), transfers through the queue.
    fn run_sync(self: &Rc<Self>, run: SyncRun) {
        let model = self.remote.model.clone();
        if !Arc::ptr_eq(&run.session, &model.session()) || !model.is_connected() {
            self.remote_error("The connection changed before the synchronization started. Nothing was changed.".into());
            return;
        }
        let plan = run.plan;
        let mut local_errors = Vec::new();
        for relative in &plan.delete_local {
            let path = run.local_root.join(relative);
            if let Err(error) = trash_with_gio(&path) {
                local_errors.push(format!("{}: {error}", path.display()));
            }
        }
        if !plan.delete_local.is_empty() {
            self.local.model.reload();
        }
        if !local_errors.is_empty() {
            self.local_error(format!("Cannot move to the Trash:\n{}", local_errors.join("\n")));
        }
        let compress = self.settings.get().compress_folder_transfers;
        let exclude_for = |is_directory: bool| if is_directory { run.exclude.clone() } else { Vec::new() };
        for transfer in &plan.uploads {
            let weak = Rc::downgrade(self);
            self.queue.enqueue_upload(
                run.session.clone(),
                run.local_root.join(&transfer.path),
                remote_path::join(&run.remote_root, &transfer.path),
                transfer.is_directory,
                false,
                compress,
                exclude_for(transfer.is_directory),
                move || {
                    if let Some(w) = weak.upgrade() {
                        w.schedule_reload(false, true);
                    }
                },
            );
        }
        for transfer in &plan.downloads {
            let weak = Rc::downgrade(self);
            self.queue.enqueue_download(
                run.session.clone(),
                remote_path::join(&run.remote_root, &transfer.path),
                run.local_root.join(&transfer.path),
                (!transfer.is_directory).then_some(transfer.size),
                transfer.is_directory,
                false,
                compress,
                exclude_for(transfer.is_directory),
                move || {
                    if let Some(w) = weak.upgrade() {
                        w.schedule_reload(true, false);
                    }
                },
            );
        }
        if plan.delete_remote.is_empty() {
            return;
        }
        let paths: Vec<String> = plan.delete_remote.iter().map(|p| remote_path::join(&run.remote_root, p)).collect();
        let title = match paths.as_slice() {
            [one] => format!("Sync: delete {}", remote_path::name(one)),
            _ => format!("Sync: delete {} items", paths.len()),
        };
        let (weak, session) = (Rc::downgrade(self), run.session.clone());
        glib::spawn_future_local(async move {
            let errors = model.trash_paths(&session, paths, title).await;
            if !Arc::ptr_eq(&session, &model.session()) {
                return;
            }
            model.reload().await;
            if let (Some(w), false) = (weak.upgrade(), errors.is_empty()) {
                w.remote_error(errors.join("\n"));
            }
        });
    }

    /// Reloads the panels once finished transfers pause, instead of once per file.
    fn schedule_reload(self: &Rc<Self>, local: bool, remote: bool) {
        let (pending_local, pending_remote) = self.pending_reload.get();
        self.pending_reload.set((pending_local || local, pending_remote || remote));
        let generation = self.reload_generation.get() + 1;
        self.reload_generation.set(generation);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
            let Some(w) = weak.upgrade() else { return };
            if w.reload_generation.get() != generation {
                return;
            }
            let (local, remote) = w.pending_reload.replace((false, false));
            if local {
                w.local.model.reload();
            }
            if remote {
                let model = w.remote.model.clone();
                glib::spawn_future_local(async move {
                    model.reload().await;
                });
            }
        });
    }

    // MARK: - Batch rename

    fn show_batch_rename(self: &Rc<Self>) {
        let side = self.active.get();
        let (paths, taken, place) = match side {
            Side::Local => {
                let selected = self.local.model.selected_items();
                let folder = self.local.model.current();
                let chosen: std::collections::HashSet<String> = selected.iter().map(|i| i.name.clone()).collect();
                let names = std::fs::read_dir(&folder)
                    .map(|entries| {
                        entries
                            .filter_map(|e| e.ok())
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .filter(|n| !chosen.contains(n))
                            .collect()
                    })
                    .unwrap_or_default();
                let paths: Vec<String> = selected.iter().map(|i| i.path.to_string_lossy().into_owned()).collect();
                let key = paths.first().map(|p| remote_path::parent(p)).unwrap_or_default();
                (paths, std::collections::HashMap::from([(key, names)]), "on this computer")
            }
            Side::Remote => {
                if !self.remote.model.is_connected() {
                    return;
                }
                let selected = self.remote.model.selected_items();
                let paths: Vec<String> = selected.iter().map(|i| i.path.clone()).collect();
                // Search results come from many folders; the server refuses taken names anyway.
                let mut taken = std::collections::HashMap::new();
                if !self.remote.model.is_showing_search() {
                    let chosen: std::collections::HashSet<&str> = paths.iter().map(String::as_str).collect();
                    let names = self
                        .remote
                        .model
                        .items
                        .borrow()
                        .iter()
                        .filter(|i| !chosen.contains(i.path.as_str()))
                        .map(|i| i.name.clone())
                        .collect();
                    taken.insert(self.remote.model.current_path(), names);
                }
                (paths, taken, "on the server")
            }
        };
        if paths.is_empty() {
            dialogs::message(&self.window, "Rename Items", "Select the items to rename first.");
            return;
        }
        let weak = Rc::downgrade(self);
        // Only names go to the assistant, and none of the excluded items.
        let exclusions = self.ai_exclusions();
        let home = match side {
            Side::Local => Some(glib::home_dir().to_string_lossy().into_owned()),
            Side::Remote => self.remote.model.home.borrow().clone(),
        };
        let assistant = rename_window::Assistant {
            model: crate::llm::from_settings(&self.settings.get()),
            excluded: Box::new(move |path| exclusions.excludes(path, home.as_deref())),
        };
        rename_window::show(&self.window, place, paths, taken, assistant, move |rows| {
            let Some(w) = weak.upgrade() else { return };
            match side {
                Side::Local => {
                    let tag = crate::site::new_id().replace('-', "")[..8].to_lowercase();
                    let outcome = batch_rename::execute(&rows, &tag, batch_rename::rename_local);
                    w.local.model.reload();
                    if !outcome.errors.is_empty() {
                        w.local_error(format!("Some items were not renamed:\n{}", outcome.errors.join("\n")));
                    }
                }
                Side::Remote => {
                    let model = w.remote.model.clone();
                    glib::spawn_future_local(async move { model.rename_batch(rows).await });
                }
            }
        });
    }

    // MARK: - Edit with upload on save

    /// F4: local files open in the editor as they are; a remote file is downloaded, opened, and
    /// uploaded again whenever the editor saves it.
    fn edit_selected_file(self: &Rc<Self>) {
        if self.active.get() == Side::Local {
            self.view_selected_file();
            return;
        }
        let Some(item) = self.remote.model.selected_items().into_iter().find(|i| !i.is_directory) else { return };
        if !self.remote.model.is_connected() {
            return;
        }
        let prefs = self.settings.get();
        let session = self.remote.model.session();
        let open = self
            .edits
            .borrow()
            .iter()
            .find(|e| {
                let e = e.borrow();
                !e.stopped && Arc::ptr_eq(&e.session, &session) && e.file.remote_path == item.path
            })
            .map(|e| e.borrow().file.local.clone());
        if let Some(local) = open {
            if let Err(error) = launchers::open_in_editor(&prefs, &local) {
                self.remote_error(format!("Cannot open {}: {error}", item.name));
            }
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (worker, path) = (session.clone(), item.path.clone());
            let copy = blocking(move || {
                let copy = worker.download_edit_copy(&path)?;
                Ok::<_, crate::ssh::SshError>((copy, worker.file_stamp(&path)))
            })
            .await;
            let Some(w) = weak.upgrade() else { return };
            let (local, stamp) = match copy {
                Ok(copy) => copy,
                Err(error) => {
                    w.remote_error(format!("Cannot edit {}: {error}", item.name));
                    return;
                }
            };
            let file = EditedFile::new(&item.path, local.clone(), stamp);
            if let Err(error) = launchers::open_in_editor(&prefs, &local) {
                file.remove_copy();
                w.remote_error(format!("Cannot open {}: {error}", item.name));
                return;
            }
            w.edits.borrow_mut().push(Rc::new(RefCell::new(RemoteEditSession {
                file,
                session,
                upload: None,
                busy: false,
                stopped: false,
            })));
            w.ensure_edit_polling();
        });
    }

    fn ensure_edit_polling(self: &Rc<Self>) {
        if self.edit_polling.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(std::time::Duration::from_secs(1), move || {
            let Some(w) = weak.upgrade() else { return glib::ControlFlow::Break };
            w.poll_edits();
            if w.edits.borrow().iter().all(|e| e.borrow().stopped) {
                w.edit_polling.set(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// Looks for saved changes in the edited copies and follows their uploads.
    fn poll_edits(self: &Rc<Self>) {
        let current = self.remote.model.session();
        let connected = self.remote.model.is_connected();
        let edits: Vec<Rc<RefCell<RemoteEditSession>>> = self.edits.borrow().clone();
        for edit in edits {
            let mut state = edit.borrow_mut();
            if state.stopped {
                continue;
            }
            // Another connection may point at another server: stop uploading there.
            if !connected || !Arc::ptr_eq(&state.session, &current) {
                state.stopped = true;
                continue;
            }
            if let Some((task, hash)) = state.upload.clone() {
                match task.state() {
                    TransferState::Completed => {
                        state.upload = None;
                        state.busy = true;
                        let (session, path, edit) = (state.session.clone(), state.file.remote_path.clone(), edit.clone());
                        glib::spawn_future_local(async move {
                            let stamp = blocking(move || session.file_stamp(&path)).await;
                            let mut state = edit.borrow_mut();
                            state.file.mark_synced(hash, stamp);
                            state.busy = false;
                        });
                    }
                    // The next save tries again; the transfer list shows why it failed.
                    TransferState::Failed(_) => state.upload = None,
                    _ => {}
                }
                continue;
            }
            if state.busy {
                continue;
            }
            let Some(hash) = state.file.saved_changes() else { continue };
            state.busy = true;
            drop(state);
            self.upload_edit(edit, hash);
        }
    }

    /// Uploads a saved copy, after asking when the server file changed since Stscp last saw it.
    fn upload_edit(self: &Rc<Self>, edit: Rc<RefCell<RemoteEditSession>>, hash: u64) {
        let (session, path) = {
            let state = edit.borrow();
            (state.session.clone(), state.file.remote_path.clone())
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let probe = (session.clone(), path.clone());
            let now = blocking(move || probe.0.file_stamp(&probe.1)).await;
            let Some(w) = weak.upgrade() else { return };
            if !edit.borrow().file.changed_on_server(now) {
                w.start_edit_upload(&edit, hash);
                return;
            }
            let name = remote_path::name(&path);
            let weak = Rc::downgrade(&w);
            dialogs::choose(
                &w.window,
                &format!("“{name}” changed on the server"),
                &format!(
                    "{path} was changed on the server after Stscp downloaded it for editing (or last uploaded your \
                     changes). Uploading your version replaces it, and that cannot be undone."
                ),
                &[("Not Now", ButtonStyle::Cancel), ("Stop Editing", ButtonStyle::Normal), ("Upload My Version", ButtonStyle::Destructive)],
                move |choice| {
                    let Some(w) = weak.upgrade() else { return };
                    match choice {
                        Some(2) => w.start_edit_upload(&edit, hash),
                        Some(1) => {
                            let mut state = edit.borrow_mut();
                            state.stopped = true;
                            state.busy = false;
                        }
                        // The next save asks again.
                        _ => edit.borrow_mut().busy = false,
                    }
                },
            );
        });
    }

    fn start_edit_upload(self: &Rc<Self>, edit: &Rc<RefCell<RemoteEditSession>>, hash: u64) {
        let (session, local, remote) = {
            let state = edit.borrow();
            (state.session.clone(), state.file.local.clone(), state.file.remote_path.clone())
        };
        if !Arc::ptr_eq(&session, &self.remote.model.session()) {
            edit.borrow_mut().busy = false;
            return;
        }
        let weak = Rc::downgrade(self);
        let task = self.queue.enqueue_upload(session, local, remote, false, false, false, Vec::new(), move || {
            if let Some(w) = weak.upgrade() {
                w.schedule_reload(false, true);
            }
        });
        let mut state = edit.borrow_mut();
        state.upload = Some((task, hash));
        state.busy = false;
    }

    fn open_terminal_for_active_panel(self: &Rc<Self>) {
        let prefs = self.settings.get();
        match self.active.get() {
            Side::Local => {
                if let Err(error) = launchers::open_terminal_in(&prefs, &self.local.model.current()) {
                    self.local_error(format!("Cannot open a terminal: {error}"));
                }
            }
            Side::Remote => {
                if !self.remote.model.is_connected() {
                    self.remote_error("Connect to a site before opening a remote terminal.".into());
                    return;
                }
                let result = self
                    .remote
                    .model
                    .session()
                    .interactive_shell_arguments(&self.remote.model.current_path())
                    .map_err(|e| e.to_string())
                    .and_then(|args| launchers::run_in_terminal(&prefs, crate::ssh::ssh_path(), &args));
                if let Err(error) = result {
                    self.remote_error(format!("Cannot open remote terminal: {error}"));
                }
            }
        }
    }

    fn view_selected_file(self: &Rc<Self>) {
        let prefs = self.settings.get();
        match self.active.get() {
            Side::Local => {
                let Some(item) = self.local.model.selected_items().into_iter().find(|i| !i.is_directory) else { return };
                if let Err(error) = launchers::open_in_editor(&prefs, &item.path) {
                    self.local_error(format!("Cannot open {}: {error}", item.name));
                }
            }
            Side::Remote => {
                let Some(item) = self.remote.model.selected_items().into_iter().find(|i| !i.is_directory) else { return };
                if !self.remote.model.is_connected() {
                    return;
                }
                let session = self.remote.model.session();
                let weak = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let path = item.path.clone();
                    let copy = blocking(move || session.download_preview_copy(&path)).await;
                    let Some(w) = weak.upgrade() else { return };
                    let result = copy.map_err(|e| e.to_string()).and_then(|c| launchers::open_in_editor(&prefs, &c));
                    if let Err(error) = result {
                        w.remote_error(format!("Cannot view {}: {error}", item.name));
                    }
                });
            }
        }
    }

    /// Opens the Permissions dialog for the active panel's selection (symbolic links are left out).
    fn show_permissions(self: &Rc<Self>) {
        let side = self.active.get();
        let (targets, skipped) = match side {
            Side::Local => self.local.model.permission_targets(),
            Side::Remote => {
                if !self.remote.model.is_connected() {
                    return;
                }
                self.remote.model.permission_targets()
            }
        };
        let Some(first) = targets.first() else {
            let message = if skipped > 0 {
                "Symbolic links have no permissions of their own; change them on the target instead."
            } else {
                "Select the items whose permissions to change first."
            };
            dialogs::message(&self.window, "Permissions", message);
            return;
        };
        let names: Vec<String> = targets.iter().map(|t| remote_path::name(&t.path)).collect();
        let mut message = crate::permissions::message(&names, skipped);
        if side == Side::Remote {
            message.push_str(" You can undo this with Undo (Ctrl+Alt+Z).");
        }
        let initial = first.mode;
        let weak = Rc::downgrade(self);
        permissions_dialog::show(&self.window, &message, initial, move |mode| {
            let Some(w) = weak.upgrade() else { return };
            match side {
                Side::Local => w.local.model.change_permissions(&targets, mode),
                Side::Remote => {
                    let (model, targets) = (w.remote.model.clone(), targets.clone());
                    glib::spawn_future_local(async move { model.change_permissions(targets, mode).await });
                }
            }
        });
    }

    fn rename_active_selection(self: &Rc<Self>) {
        let name = match self.active.get() {
            Side::Local => self.local.model.selected_items().into_iter().next().map(|i| i.name),
            // Search results show a path below the searched folder; only the last part is renamed.
            Side::Remote => self.remote.model.selected_items().into_iter().next().map(|i| remote_path::name(&i.path)),
        };
        let Some(name) = name else { return };
        let side = self.active.get();
        let weak = Rc::downgrade(self);
        dialogs::text_input(&self.window, "Rename", &format!("Enter a new name for {name}."), &name, "Rename",
            move |text| {
                let Some(w) = weak.upgrade() else { return };
                match side {
                    Side::Local => w.local.model.rename_selected(&text),
                    Side::Remote => {
                        let model = w.remote.model.clone();
                        glib::spawn_future_local(async move { model.rename_selected(&text).await });
                    }
                }
            });
    }

    fn new_folder_in_active_panel(self: &Rc<Self>) {
        let side = self.active.get();
        let location = match side {
            Side::Local => self.local.model.current().to_string_lossy().into_owned(),
            Side::Remote => {
                if !self.remote.model.is_connected() {
                    return;
                }
                self.remote.model.current_path()
            }
        };
        let weak = Rc::downgrade(self);
        dialogs::text_input(&self.window, "New Folder", &format!("Create a folder in {location}."), "New Folder",
            "Create", move |text| {
                let Some(w) = weak.upgrade() else { return };
                match side {
                    Side::Local => w.local.model.create_folder(&text),
                    Side::Remote => {
                        let model = w.remote.model.clone();
                        glib::spawn_future_local(async move { model.create_folder(&text).await });
                    }
                }
            });
    }

    fn confirm_delete(self: &Rc<Self>) {
        let side = self.active.get();
        let names: Vec<String> = match side {
            Side::Local => self.local.model.selected_items().into_iter().map(|i| i.name).collect(),
            Side::Remote => self.remote.model.selected_items().into_iter().map(|i| i.name).collect(),
        };
        if names.is_empty() {
            return;
        }
        let message = match (side, names.as_slice()) {
            (Side::Local, [one]) => format!("Move {one} to Trash?"),
            (Side::Local, _) => format!("Move {} selected items to Trash?", names.len()),
            (Side::Remote, _) => {
                let paths: Vec<String> = self.remote.model.selected_items().into_iter().map(|i| i.path).collect();
                journal::delete_message(&names, self.remote.model.home.borrow().as_deref(), &paths)
            }
        };
        let weak = Rc::downgrade(self);
        dialogs::choose(&self.window, "Delete selected items?", &message,
            &[("Cancel", ButtonStyle::Cancel), ("Delete", ButtonStyle::Destructive)], move |choice| {
                let (Some(w), Some(_)) = (weak.upgrade(), choice) else { return };
                match side {
                    Side::Local => w.local.model.delete_selected(),
                    Side::Remote => {
                        let model = w.remote.model.clone();
                        glib::spawn_future_local(async move { model.delete_selected().await });
                    }
                }
            });
    }

    /// Shared by Copy/Move from the local panel and dropping local rows onto the remote panel.
    fn upload_entries(self: &Rc<Self>, entries: Vec<LocalEntry>, is_move: bool) {
        if !self.remote.model.is_connected() || entries.is_empty() {
            return;
        }
        let base = self.remote.model.current_path();
        let candidates = entries
            .into_iter()
            .map(|entry| {
                let local_path = PathBuf::from(&entry.path);
                let name = local_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                UploadCandidate {
                    local_path,
                    is_directory: entry.is_directory,
                    remote_path: remote_path::join(&base, &name),
                    exclude: Vec::new(),
                }
            })
            .collect();
        self.upload_to(candidates, is_move);
    }

    /// Checks which remote targets exist, then proposes the uploads.
    fn upload_to(self: &Rc<Self>, candidates: Vec<UploadCandidate>, is_move: bool) {
        if !self.remote.model.is_connected() || candidates.is_empty() {
            return;
        }
        let session = self.remote.model.session();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let probe = session.clone();
            let paths: Vec<String> = candidates.iter().map(|c| c.remote_path.clone()).collect();
            let kinds = blocking(move || probe.item_kinds(&paths)).await;
            let Some(w) = weak.upgrade() else { return };
            if !Arc::ptr_eq(&session, &w.remote.model.session()) {
                return;
            }
            let kinds = match kinds {
                Ok(kinds) => kinds,
                Err(error) => {
                    w.remote_error(error.to_string());
                    return;
                }
            };
            let mut items = Vec::new();
            let mut mismatched = Vec::new();
            for (candidate, kind) in candidates.into_iter().zip(kinds) {
                let name = remote_path::name(&candidate.remote_path);
                let existing = match kind {
                    ItemKind::Missing => None,
                    ItemKind::Directory => Some(true),
                    ItemKind::File => Some(false),
                };
                // A file and a folder with the same name cannot replace each other; scp would nest one inside the other.
                if existing.is_some_and(|is_dir| is_dir != candidate.is_directory) {
                    mismatched.push(name);
                    continue;
                }
                items.push(PlannedTransfer {
                    name,
                    local_path: candidate.local_path,
                    remote_path: candidate.remote_path,
                    is_directory: candidate.is_directory,
                    remote_size: None,
                    exists: existing.is_some(),
                    exclude: candidate.exclude,
                });
            }
            w.propose(TransferPlan { direction: Direction::Upload, is_move, session, items, mismatched });
        });
    }

    /// Shared by Copy/Move from the remote panel and dropping remote rows onto the local panel.
    fn download_entries(self: &Rc<Self>, entries: Vec<RemoteEntry>, is_move: bool) {
        if !self.remote.model.is_connected() || entries.is_empty() {
            return;
        }
        let folder = self.local.model.current();
        let candidates = entries
            .into_iter()
            .map(|entry| DownloadCandidate {
                local_path: folder.join(remote_path::name(&entry.path)),
                remote_path: entry.path,
                is_directory: entry.is_directory,
                size: entry.size,
                exclude: Vec::new(),
            })
            .collect();
        self.download_to(candidates, is_move);
    }

    /// Checks which local targets exist, then proposes the downloads.
    fn download_to(self: &Rc<Self>, candidates: Vec<DownloadCandidate>, is_move: bool) {
        if !self.remote.model.is_connected() || candidates.is_empty() {
            return;
        }
        let mut items = Vec::new();
        let mut mismatched = Vec::new();
        for candidate in candidates {
            let name = remote_path::name(&candidate.remote_path);
            let existing = std::fs::metadata(&candidate.local_path).ok().map(|m| m.is_dir());
            if existing.is_some_and(|is_dir| is_dir != candidate.is_directory) {
                mismatched.push(name);
                continue;
            }
            items.push(PlannedTransfer {
                name,
                local_path: candidate.local_path,
                remote_path: candidate.remote_path,
                is_directory: candidate.is_directory,
                remote_size: candidate.size,
                exists: existing.is_some(),
                exclude: candidate.exclude,
            });
        }
        let session = self.remote.model.session();
        self.propose(TransferPlan { direction: Direction::Download, is_move, session, items, mismatched });
    }

    /// Starts conflict-free plans immediately; otherwise asks before anything is replaced.
    /// While one question is open, later plans wait their turn.
    fn propose(self: &Rc<Self>, plan: TransferPlan) {
        if self.asking_overwrite.get() {
            self.pending_plans.borrow_mut().push_back(plan);
            return;
        }
        if plan.conflicts().is_empty() {
            if !plan.mismatched.is_empty() {
                self.report_skipped(&plan);
            }
            self.start(&plan, false);
            return;
        }
        let conflicts = plan.conflicts();
        let title = match conflicts.as_slice() {
            [one] if one.is_directory => format!("Folder \"{}\" already exists", one.name),
            [one] => format!("\"{}\" already exists", one.name),
            many => format!("{} items already exist", many.len()),
        };
        let message = self.overwrite_message(&plan);
        let mut buttons = vec![("Cancel", ButtonStyle::Cancel)];
        let can_skip = conflicts.len() < plan.items.len();
        if can_skip {
            buttons.push(("Skip Existing", ButtonStyle::Normal));
        }
        buttons.push(("Overwrite", ButtonStyle::Destructive));
        let overwrite_index = buttons.len() - 1;
        // Configuration files about to be replaced on the server can be reviewed first.
        let review: Vec<(PreviewFile, PreviewFile)> = if plan.direction == Direction::Upload {
            conflicts
                .iter()
                .filter(|c| !c.is_directory && crate::ai_preview::is_config_name(&c.name))
                .map(|c| {
                    (
                        PreviewFile::Local(c.local_path.clone()),
                        PreviewFile::Remote { session: plan.session.clone(), path: c.remote_path.clone() },
                    )
                })
                .filter(|(local, server)| !self.preview_excluded(local) && !self.preview_excluded(server))
                .take(4)
                .collect()
        } else {
            Vec::new()
        };
        let review_index = (!review.is_empty() && crate::llm::from_settings(&self.settings.get()).is_ok()).then(|| {
            buttons.insert(buttons.len() - 1, ("Check Changes with AI…", ButtonStyle::Normal));
            buttons.len() - 2
        });
        let overwrite_index = if review_index.is_some() { overwrite_index + 1 } else { overwrite_index };
        let weak = Rc::downgrade(self);
        let plan = Rc::new(plan);
        self.asking_overwrite.set(true);
        dialogs::choose(&self.window, &title, &message, &buttons, move |choice| {
            let Some(w) = weak.upgrade() else { return };
            if choice.is_some() && choice == review_index {
                // Stays "asking" meanwhile, so later plans keep waiting; the question returns after.
                let (settings_parent, settings) = (w.window.clone(), w.settings.clone());
                let weak = Rc::downgrade(&w);
                let again = plan.clone();
                ai_preview::show(
                    &w.window,
                    crate::llm::from_settings(&w.settings.get()),
                    ai_preview::Mode::Review(review.clone()),
                    move || show_settings(&settings_parent, settings.clone()),
                    move || {
                        if let Some(w) = weak.upgrade() {
                            w.asking_overwrite.set(false);
                            w.propose((*again).clone());
                        }
                    },
                );
                return;
            }
            w.asking_overwrite.set(false);
            match choice {
                Some(index) if index == overwrite_index => w.start(&plan, true),
                Some(_) => w.start(&plan, false),
                None => {}
            }
            let next = w.pending_plans.borrow_mut().pop_front();
            if let Some(next) = next {
                w.propose(next);
            }
        });
    }

    fn overwrite_message(&self, plan: &TransferPlan) -> String {
        let conflicts = plan.conflicts();
        // Command-bar plans may target any folder, so name the one the conflicts are in.
        let mut folders: Vec<String> = conflicts
            .iter()
            .map(|c| match plan.direction {
                Direction::Upload => remote_path::parent(&c.remote_path),
                Direction::Download => c.local_path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
            })
            .collect();
        folders.sort();
        folders.dedup();
        let folder = if folders.len() == 1 { format!("in {}", folders[0]) } else { "in their destination folders".into() };
        let place = match plan.direction {
            Direction::Upload => format!("on the server {folder}"),
            Direction::Download => folder,
        };
        let names: Vec<String> = conflicts.iter().map(|c| c.name.clone()).collect();
        let mut lines = vec![format!("Already {place}: {}.", name_list(&names))];
        lines.push("Overwriting replaces existing files and cannot be undone.".into());
        if conflicts.iter().any(|c| c.is_directory) {
            lines.push("Existing folders are merged: files with the same names inside them are replaced.".into());
        }
        let fresh = plan.items.len() - conflicts.len();
        if fresh > 0 {
            lines.push(format!("Skip Existing transfers only the {fresh} new item{}.", if fresh == 1 { "" } else { "s" }));
        }
        if !plan.mismatched.is_empty() {
            lines.push(format!("Always skipped (file/folder type differs): {}.", name_list(&plan.mismatched)));
        }
        if plan.is_move {
            lines.push("Moved sources are removed only after their copy is verified; skipped items stay where they are.".into());
        }
        lines.join("\n\n")
    }

    fn start(self: &Rc<Self>, plan: &TransferPlan, including_existing: bool) {
        // The user may have reconnected elsewhere while the question was open.
        if !Arc::ptr_eq(&plan.session, &self.remote.model.session()) || !self.remote.model.is_connected() {
            if !plan.items.is_empty() {
                self.remote_error("The connection changed before the transfer started. Nothing was transferred.".into());
            }
            return;
        }
        let compress = self.settings.get().compress_folder_transfers;
        for item in plan.items.iter().filter(|i| including_existing || !i.exists) {
            let weak = Rc::downgrade(self);
            let is_move = plan.is_move;
            match plan.direction {
                Direction::Upload => {
                    self.queue.enqueue_upload(
                        plan.session.clone(),
                        item.local_path.clone(),
                        item.remote_path.clone(),
                        item.is_directory,
                        is_move,
                        compress,
                        item.exclude.clone(),
                        move || {
                            let Some(w) = weak.upgrade() else { return };
                            let model = w.remote.model.clone();
                            glib::spawn_future_local(async move {
                                model.reload().await;
                            });
                            if is_move {
                                w.local.model.reload();
                            }
                        },
                    );
                }
                Direction::Download => self.queue.enqueue_download(
                    plan.session.clone(),
                    item.remote_path.clone(),
                    item.local_path.clone(),
                    item.remote_size,
                    item.is_directory,
                    is_move,
                    compress,
                    item.exclude.clone(),
                    move || {
                        let Some(w) = weak.upgrade() else { return };
                        w.local.model.reload();
                        if is_move {
                            let model = w.remote.model.clone();
                            glib::spawn_future_local(async move {
                                model.reload().await;
                            });
                        }
                    },
                ),
            }
        }
    }

    fn report_skipped(&self, plan: &TransferPlan) {
        let message = format!(
            "Skipped {}: the destination already has a file where a folder would go, or a folder where a file would go.",
            name_list(&plan.mismatched)
        );
        match plan.direction {
            Direction::Upload => self.remote_error(message),
            Direction::Download => self.local_error(message),
        }
    }
}

fn show_shortcuts(parent: &gtk::ApplicationWindow) {
    let rows = [
        ("F3", "View in editor"),
        ("F4", "Edit in editor; a remote file is uploaded again after each save"),
        ("Ctrl+Y", "Quick view: show the selected text, log or image below the panels"),
        ("Shift+F3", "AI preview: summarize, explain or compare the selected file"),
        ("F5", "Copy to other panel"),
        ("F6", "Move to other panel"),
        ("F2 / Ctrl+Enter", "Rename"),
        ("Shift+F2", "Rename the selected items by a template or regular expression"),
        ("Ctrl+Shift+C", "Compare and synchronize the local and remote folders"),
        ("F7 / Ctrl+Shift+N", "New folder"),
        ("F8 / Delete", "Delete"),
        ("Ctrl+R", "Refresh"),
        ("Ctrl+H", "Show hidden files"),
        ("Ctrl+1 / Ctrl+2", "Focus local / remote panel"),
        ("Backspace", "Go to parent folder"),
        ("Ctrl+Shift+S", "Site Manager"),
        ("Ctrl+Shift+D", "Disconnect"),
        ("Ctrl+Shift+T", "Open terminal (SSH shell in the remote panel)"),
        ("Ctrl+K", "Command bar: describe what to do in your own words"),
        ("Ctrl+Shift+F", "Smart search: find files on the server by description"),
        ("Ctrl+Alt+Z", "Undo the last change on the server (deletes go to ~/.stscp-trash)"),
        ("Ctrl+N", "New window"),
        ("Ctrl+,", "Settings"),
        ("Ctrl+Q", "Quit"),
    ];
    let text = rows.iter().map(|(keys, what)| format!("{keys}\t{what}")).collect::<Vec<_>>().join("\n");
    dialogs::message(parent, "Keyboard Shortcuts", &text);
}

pub fn show_settings(parent: &impl IsA<gtk::Window>, settings: Rc<Settings>) {
    settings_window::show(parent, settings);
}
