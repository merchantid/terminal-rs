//! The window: title bar, sidebar, tabs, the terminal pane, right panel, status bar.
//!
//! It owns no data. Sessions, projects and settings live in the `Store`; this view keeps
//! only what is about *looking* — which page is up, the back/forward trail, what is being
//! renamed — and re-reads the store whenever it notifies.

use crate::history::HistoryEntry;
use crate::projects::{self, Project, TabEntry};
use crate::settings::{InspectorTab, SidebarPanel, ThemePref};
use crate::store::{Store, StoreEvent};
use crate::ui::commands::{Commands, CommandsEvent};
use crate::ui::open::{OpenEvent, OpenPage};
use crate::ui::terminal::TerminalView;
use crate::ui::theme::{self, Tok, fs, icon, project_icon};
use crate::ui::{import, settings_view};
use gpui::AppContext as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseMoveEvent, ParentElement as _, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, actions, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, TitleBar, WindowExt as _};
use std::collections::HashMap;
use std::time::Duration;

actions!(
    workspace,
    [
        NewTerminal,
        NewGroup,
        CloseTerminal,
        RestartTerminal,
        PinTerminal,
        CommandHistory,
        FindInTerminal,
        ToggleSidebar,
        ToggleInspector,
        OpenFolder,
        OpenSettings,
        Quit
    ]
);

/// The shortcuts, once: the key bindings, the native menu and the Settings list are all
/// built from this, so they cannot drift apart.
pub const SHORTCUTS: [(&str, &str, &str); 11] = [
    ("New Terminal", "cmd-t", "⌘T"),
    ("Close Terminal", "cmd-w", "⌘W"),
    ("Restart Terminal", "cmd-r", "⌘R"),
    ("Pin Terminal", "cmd-d", "⌘D"),
    ("Command History", "cmd-p", "⌘P"),
    ("Find in Terminal", "cmd-f", "⌘F"),
    ("Toggle Sidebar", "cmd-b", "⌘B"),
    ("Right Panel", "cmd-i", "⌘I"),
    ("Open Folder…", "cmd-o", "⌘O"),
    ("Settings…", "cmd-,", "⌘,"),
    ("New Group", "cmd-n", "⌘N"),
];

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Open,
    Command,
}

#[derive(Clone, Copy, PartialEq)]
pub enum RenameTarget {
    Terminal(i64),
    Project(i64),
    Group(i64),
}

pub struct Rename {
    pub target: RenameTarget,
    pub input: Entity<InputState>,
    _subscription: Subscription,
}

#[derive(Clone, Copy, PartialEq)]
enum Resize {
    Sidebar,
    Inspector,
}

const SIDEBAR: (f32, f32, f32) = (180., 520., 260.);
const INSPECTOR: (f32, f32, f32) = (240., 560., 300.);

pub struct Workspace {
    pub store: Entity<Store>,
    focus: FocusHandle,
    views: HashMap<i64, Entity<TerminalView>>,
    pub page: Option<Page>,
    /// Terminals looked at before / after this one. Not browser history: only what was on
    /// screen counts, so Back always lands on a terminal.
    past: Vec<i64>,
    future: Vec<i64>,
    shown: Option<i64>,
    /// Terminals where a command finished while nobody was looking. Marks the tab and its group.
    pub unread: std::collections::HashSet<i64>,
    jumping: bool,
    pub active_project: Option<i64>,
    pub filter: Entity<InputState>,
    /// Sort choice per sidebar panel, in `SidebarPanel` order. Not persisted.
    pub sorts: [usize; 4],
    pub rename: Option<Rename>,
    find: Entity<InputState>,
    find_open: bool,
    pub bookmarks: Vec<TabEntry>,
    pub tabs: Vec<TabEntry>,
    pub commands: Vec<HistoryEntry>,
    open_page: Entity<OpenPage>,
    command_page: Entity<Commands>,
    palette: Entity<Commands>,
    resizing: Option<(Resize, f32)>,
    /// The settings as last applied, to notice when the look changed.
    seen: crate::settings::Settings,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Workspace {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(filter_placeholder(store.read(cx).settings.sidebar_panel)).clean_on_escape());
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find in terminal…"));
        let open_page = cx.new(|cx| OpenPage::new(store.clone(), window, cx));
        let command_page = cx.new(|cx| Commands::new(store.clone(), false, window, cx));
        let palette = cx.new(|cx| Commands::new(store.clone(), true, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&store, window, Self::on_store_event),
            cx.observe_in(&store, window, |this, _, window, cx| this.store_changed(window, cx)),
            cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh(cx);
                }
            }),
            cx.subscribe_in(&find, window, |this, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    this.with_active_view(cx, |view, cx| view.find(&query, cx));
                }
                InputEvent::PressEnter { shift, .. } => {
                    let forward = !*shift;
                    this.with_active_view(cx, |view, cx| view.find_step(forward, cx));
                }
                _ => {}
            }),
            cx.subscribe_in(&open_page, window, |this, _, event: &OpenEvent, window, cx| match event {
                OpenEvent::Close => this.show_terminal(window, cx),
                OpenEvent::Terminal { cwd, project } => {
                    this.open_terminal_at(*project, cwd, "", window, cx);
                }
            }),
            cx.subscribe_in(&command_page, window, Self::on_commands_event),
            cx.subscribe_in(&palette, window, Self::on_commands_event),
            cx.observe_window_appearance(window, |this, window, cx| {
                let settings = this.store.read(cx).settings.clone();
                theme::apply(&settings, Some(window), cx);
            }),
            cx.observe_window_activation(window, |_, _, cx| cx.notify()),
            // A closed menu or dialog can take the focus with it. With nothing focused no
            // shortcut reaches this view, so the keyboard would be dead until a click.
            cx.on_focus_lost(window, |this, window, cx| match this.page {
                None => this.focus_terminal(window, cx),
                Some(_) => window.focus(&this.focus, cx),
            }),
        ];
        let mut this = Self {
            focus: cx.focus_handle(),
            views: HashMap::new(),
            page: None,
            past: Vec::new(),
            future: Vec::new(),
            shown: None,
            unread: Default::default(),
            jumping: false,
            active_project: None,
            filter,
            sorts: [0; 4],
            rename: None,
            find,
            find_open: false,
            bookmarks: Vec::new(),
            tabs: Vec::new(),
            commands: Vec::new(),
            open_page,
            command_page,
            palette,
            resizing: None,
            seen: store.read(cx).settings.clone(),
            store,
            _subscriptions: subscriptions,
        };
        let ids: Vec<i64> = this.store.read(cx).sessions.iter().map(|s| s.id).collect();
        for id in ids {
            this.attach(id, window, cx);
        }
        // An empty window is a dead end; the first launch should already be a prompt.
        if this.views.is_empty() {
            this.store.update(cx, |store, cx| store.open_terminal(None, None, "", "", cx));
        }
        this.store_changed(window, cx);
        this
    }

    // ---- store ----------------------------------------------------------------------------

    fn attach(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        if let Some(view) = TerminalView::new_entity(store, id, window, cx) {
            self.views.insert(id, view);
        }
    }

    fn on_store_event(&mut self, _: &Entity<Store>, event: &StoreEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            StoreEvent::Wakeup(_) => {}
            StoreEvent::Opened(id) => {
                self.attach(*id, window, cx);
                // The view did not exist yet when the store made this terminal active.
                if self.store.read(cx).active == Some(*id) && self.page.is_none() && self.rename.is_none() {
                    self.focus_terminal(window, cx);
                }
            }
            StoreEvent::Removed(id) => {
                self.views.remove(id);
                self.unread.remove(id);
                self.past.retain(|p| p != id);
                self.future.retain(|p| p != id);
            }
            StoreEvent::Error(message) => window.push_notification(Notification::error(message.clone()), cx),
            StoreEvent::UpdateReady(version) => {
                let note = Notification::new()
                    .title(format!("Version {version} is ready"))
                    .message("It installs when you quit. Restarting now closes the running shells.")
                    .action(|_, _, cx| {
                        Button::new("restart").small().label("Restart now").on_click(cx.listener(|_, _, _, cx| {
                            crate::update::relaunch_after_quit();
                            cx.quit();
                        }))
                    })
                    .timeout(None);
                window.push_notification(note, cx);
            }
            StoreEvent::Finished { session, title, body, failed } => {
                // Whoever is watching the terminal already saw it finish.
                let active = window.is_window_active();
                if active && self.page.is_none() && self.store.read(cx).active == Some(*session) {
                    return;
                }
                self.unread.insert(*session);
                let (this, id) = (cx.entity().downgrade(), *session);
                let note = Notification::new()
                    .title(title.clone())
                    .message(body.clone())
                    .with_type(if *failed { NotificationType::Error } else { NotificationType::Success })
                    .action(move |_, _, cx| {
                        let this = this.clone();
                        Button::new("open").small().label("Open").on_click(cx.listener(move |note, _, window, cx| {
                            let _ = this.update(cx, |this, cx| this.select(id, window, cx));
                            note.dismiss(window, cx);
                        }))
                    })
                    .timeout(Some(Duration::from_secs(8)));
                window.push_notification(note, cx);
                if !active {
                    cx.show_system_notification(gpui::SystemNotification {
                        tag: format!("command-{session}").into(),
                        title: title.clone().into(),
                        body: body.clone().into(),
                        actions: Vec::new(),
                    });
                }
            }
        }
    }

    /// Runs after every store notify: follow the active terminal, re-read the cached lists.
    fn store_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (active, alive) = {
            let store = self.store.read(cx);
            (store.active, self.shown.is_some_and(|id| store.session(id).is_some()))
        };
        if active != self.shown {
            if let Some(previous) = self.shown.filter(|_| alive && !self.jumping) {
                self.past.push(previous);
                if self.past.len() > 50 {
                    self.past.remove(0);
                }
                self.future.clear();
            }
            self.jumping = false;
            self.shown = active;
            if let Some(id) = active {
                self.unread.remove(&id);
            }
            if let Some(project) = active.and_then(|id| self.store.read(cx).session(id)).and_then(|s| s.project_id) {
                self.active_project = Some(project);
            }
            if self.find_open {
                self.close_find(window, cx);
            }
            if self.page.is_none() && self.rename.is_none() {
                self.focus_terminal(window, cx);
            }
        }
        let settings = self.store.read(cx).settings.clone();
        if !theme::same_look(&self.seen, &settings) {
            theme::apply(&settings, Some(window), cx);
        }
        self.seen = settings;
        if self.active_project.is_some_and(|id| self.store.read(cx).project(id).is_none()) {
            self.active_project = None;
        }
        self.refresh(cx);
    }

    /// Re-reads the lists the sidebar and right panel show from the database.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value().to_string();
        let store = self.store.read(cx);
        let panel = store.settings.sidebar_panel;
        self.bookmarks = projects::list_tabs(&store.conn, true, "", false);
        self.tabs = match panel {
            SidebarPanel::Bookmark => projects::list_tabs(&store.conn, true, &query, self.sorts[2] == 1),
            SidebarPanel::History => projects::list_tabs(&store.conn, false, &query, self.sorts[3] == 1),
            _ => Vec::new(),
        };
        self.commands = match store.active_session() {
            Some(session) if store.settings.inspector_open && store.settings.inspector_tab == InspectorTab::Command => {
                crate::history::list_history(
                    &store.conn,
                    &crate::history::HistoryQuery { cwd: Some(session.cwd.clone()), sort: crate::history::HistorySort::Recent, limit: 60, ..Default::default() },
                )
            }
            _ => Vec::new(),
        };
        cx.notify();
    }

    fn with_active_view(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut TerminalView, &mut Context<TerminalView>)) {
        let active = self.store.read(cx).active;
        if let Some(view) = active.and_then(|id| self.views.get(&id)) {
            view.update(cx, f);
        }
    }

    pub fn focus_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.store.read(cx).active;
        match active.and_then(|id| self.views.get(&id)) {
            Some(view) => window.focus(&view.focus_handle(cx), cx),
            None => window.focus(&self.focus, cx),
        }
    }

    // ---- what the shortcuts, menus and rows do ----------------------------------------------

    pub fn is_bookmarked(&self, id: i64) -> bool {
        self.bookmarks.iter().any(|b| b.id == id)
    }

    /// Leaves a page for the terminal that was on screen.
    pub fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub fn select(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        self.store.update(cx, |store, cx| store.activate(id, cx));
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// A new terminal in a project: in its folder when it has exactly one, else at home.
    pub fn open_terminal(&mut self, project: Option<i64>, cwd: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = cwd.map(str::to_string).unwrap_or_else(|| {
            let store = self.store.read(cx);
            match project.and_then(|id| store.project(id)).map(|p| p.folders.as_slice()) {
                Some([only]) => only.path.clone(),
                _ => String::new(),
            }
        });
        self.open_terminal_at(project, &cwd, "", window, cx);
    }

    pub fn open_terminal_at(&mut self, project: Option<i64>, cwd: &str, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        // A new terminal is a new tab in the group on screen.
        self.store.update(cx, |store, cx| store.open_terminal(project, store.active_session().map(|s| s.group_id), cwd, title, cx));
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub fn new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        self.store.update(cx, |store, cx| store.open_terminal(None, None, "", "", cx));
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub fn select_group(&mut self, group: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        self.store.update(cx, |store, cx| store.activate_group(group, cx));
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// One terminal closes like a tab does. Several at once is worth a question first.
    pub fn close_group(&mut self, group: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (count, name) = {
            let store = self.store.read(cx);
            (store.sessions.iter().filter(|s| s.group_id == group).count(), store.group_name(group))
        };
        let store = self.store.clone();
        if count < 2 {
            return store.update(cx, |store, cx| store.close_group(group, cx));
        }
        window.open_alert_dialog(cx, move |alert, _, _| {
            let store = store.clone();
            alert
                .title(format!("Close group “{name}”?"))
                .description(format!("Its {count} terminals will be stopped."))
                .confirm()
                .ok_text("Close")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    store.update(cx, |store, cx| store.close_group(group, cx));
                    true
                })
        });
    }

    pub fn close(&mut self, id: i64, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.close_terminal(id, cx));
    }

    pub fn restart(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.jumping = true;
        self.store.update(cx, |store, cx| store.restart_terminal(id, cx));
        self.store_changed(window, cx);
    }

    pub fn toggle_bookmark(&mut self, id: i64, cx: &mut Context<Self>) {
        let on = !self.is_bookmarked(id);
        self.store.update(cx, |store, cx| {
            projects::set_tab_bookmark(&store.conn, id, on);
            cx.notify();
        });
    }

    pub fn forget_tab(&mut self, id: i64, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            // A live terminal keeps its row: it is what the session's id points at.
            if store.session(id).is_none() {
                projects::delete_tab(&store.conn, id);
            }
            cx.notify();
        });
    }

    pub fn select_project(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.active_project = Some(id);
        let (first, active_in) = {
            let store = self.store.read(cx);
            (store.sessions_of(Some(id)).next().map(|s| s.id), store.active_session().is_some_and(|s| s.project_id == Some(id)))
        };
        match first {
            Some(first) if !active_in => self.select(first, window, cx),
            _ => cx.notify(),
        }
    }

    /// "No project" made current: the strip then shows a terminal that belongs to none.
    ///
    /// A strip here is a group, not a project, so this cannot filter it — it moves to the
    /// first ungrouped terminal instead, which is the one thing that both makes the rail's
    /// selection true and puts those terminals in front of you.
    pub fn select_loose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_project = None;
        let first = self.store.read(cx).sessions.iter().find(|s| s.project_id.is_none()).map(|s| s.id);
        match first {
            Some(id) => self.select(id, window, cx),
            None => cx.notify(),
        }
    }

    pub fn run_preset(&mut self, id: i64, cx: &mut Context<Self>) {
        let project = self.store.read(cx).presets.iter().find(|p| p.id == id).map(|p| p.project_id);
        if project.is_some() {
            self.active_project = project;
            self.page = None;
            self.store.update(cx, |store, cx| store.run_preset(id, cx));
        }
    }

    /// A new project, shown where it lives and ready to be named.
    pub fn add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_panel(SidebarPanel::Project, window, cx);
        if let Some(id) = self.store.update(cx, |store, cx| store.create_project("New project", cx)) {
            self.start_rename(RenameTarget::Project(id), window, cx);
        }
    }

    pub fn set_panel(&mut self, panel: SidebarPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.page = None;
        let placeholder = filter_placeholder(panel);
        self.filter.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(placeholder, window, cx);
        });
        self.store.update(cx, |store, cx| {
            store.update_settings(cx, |s| {
                s.sidebar_panel = panel;
                s.sidebar_open = true;
            })
        });
        self.refresh(cx);
    }

    fn go_back(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (from, to) = if forward { (&mut self.future, &mut self.past) } else { (&mut self.past, &mut self.future) };
        let Some(target) = from.pop() else { return };
        if let Some(current) = self.shown {
            to.push(current);
        }
        self.jumping = true;
        self.select(target, window, cx);
    }

    fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.update_settings(cx, |s| s.inspector_open = !s.inspector_open));
        self.refresh(cx);
    }

    pub fn show_inspector_tab(&mut self, tab: InspectorTab, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.update_settings(cx, |s| s.inspector_tab = tab));
        self.refresh(cx);
    }

    fn cycle_theme(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.update_settings(cx, |s| {
                s.theme = match s.theme {
                    ThemePref::System => ThemePref::Light,
                    ThemePref::Light => ThemePref::Dark,
                    ThemePref::Dark => ThemePref::System,
                }
            })
        });
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.active_project;
        self.palette.update(cx, |palette, cx| palette.open(project, window, cx));
        let palette = self.palette.clone();
        window.open_dialog(cx, move |dialog, _, _| dialog.w(px(672.)).close_button(false).p_0().child(palette.clone()));
    }

    fn on_commands_event(&mut self, _: &Entity<Commands>, event: &CommandsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let CommandsEvent::Insert(text) = event;
        window.close_all_dialogs(cx);
        self.page = None;
        // Typed at the prompt, never run: a command recalled from history is a draft.
        self.with_active_view(cx, |view, cx| view.insert(text, cx));
        self.focus_terminal(window, cx);
        cx.notify();
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = true;
        let query = self.find.read(cx).value().to_string();
        self.with_active_view(cx, |view, cx| view.find(&query, cx));
        self.find.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.with_active_view(cx, |view, cx| view.end_find(cx));
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub fn delete_project(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.store.read(cx).project(id).map(|p| p.name.clone()) else { return };
        let store = self.store.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let store = store.clone();
            alert
                .title(format!("Delete project “{name}”?"))
                .description("Its terminals will be stopped too.")
                .confirm()
                .ok_text("Delete")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    store.update(cx, |store, cx| store.delete_project(id, cx));
                    true
                })
        });
    }

    // ---- rename -----------------------------------------------------------------------------

    pub fn start_rename(&mut self, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let current = {
            let store = self.store.read(cx);
            match target {
                RenameTarget::Terminal(id) => store.session(id).map(|s| s.title.clone()),
                RenameTarget::Project(id) => store.project(id).map(|p| p.name.clone()),
                RenameTarget::Group(id) => Some(store.group_name(id)),
            }
        };
        let Some(current) = current else { return };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.end_rename(true, window, cx);
            }
        });
        self.rename = Some(Rename { target, input, _subscription: subscription });
        cx.notify();
    }

    pub fn end_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename.take() else { return };
        if save {
            let text = rename.input.read(cx).value().trim().to_string();
            self.store.update(cx, |store, cx| match rename.target {
                // Blank goes back to the folder name; for a project it would just be a hole.
                RenameTarget::Terminal(id) => store.rename_terminal(id, &text, cx),
                RenameTarget::Project(id) if !text.is_empty() => store.rename_project(id, &text, cx),
                RenameTarget::Project(_) => {}
                RenameTarget::Group(id) => store.rename_group(id, &text, cx),
            });
        }
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// The field that replaces a title while it is being renamed.
    pub fn rename_field(&self, target: RenameTarget, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rename = self.rename.as_ref().filter(|r| r.target == target)?;
        Some(
            div()
                .flex_1()
                .min_w(px(96.))
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.end_rename(false, window, cx);
                    }
                }))
                .child(Input::new(&rename.input).xsmall())
                .into_any_element(),
        )
    }

    // ---- keys -------------------------------------------------------------------------------

    /// ⌘1–9 picks a tab, ⌃1–9 a group, ⌘⇧1–9 runs a preset. Read in the capture phase:
    /// the terminal would otherwise turn ⌃1 into a control byte.
    fn digit_keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (key, m) = (&event.keystroke.key, event.keystroke.modifiers);
        let Some(n) = "123456789".find(key.as_str()).or_else(|| "!@#$%^&*(".find(key.as_str())).filter(|_| key.len() == 1) else { return };
        let pick = if m.platform && m.shift && !m.control && !m.alt {
            let preset = self.store.read(cx).presets.iter().filter(|p| Some(p.project_id) == self.active_project).nth(n).map(|p| p.id);
            preset.map(|id| self.run_preset(id, cx)).is_some()
        } else if m.platform && !m.shift && !m.control && !m.alt {
            let tab = self.tab_ids(cx).get(n).copied();
            tab.map(|id| self.select(id, window, cx)).is_some()
        } else if m.control && !m.platform && !m.shift && !m.alt {
            let group = self.store.read(cx).groups.get(n).map(|g| g.id);
            group.map(|id| self.select_group(id, window, cx)).is_some()
        } else {
            false
        };
        if pick {
            cx.stop_propagation();
        }
    }

    /// A key nobody took — focus was left on a button or a closed popover. It was meant for
    /// the terminal, so it goes there, and so does the focus.
    fn stray_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.page.is_some() || window.has_focused_input(cx) {
            return;
        }
        let active = self.store.read(cx).active;
        if let Some(view) = active.and_then(|id| self.views.get(&id)).cloned()
            && !view.focus_handle(cx).is_focused(window)
        {
            window.focus(&view.focus_handle(cx), cx);
            view.update(cx, |view, cx| view.key_down(event, window, cx));
            cx.stop_propagation();
        }
    }

    /// The tabs on the strip: the terminals of the group on screen.
    fn tab_ids(&self, cx: &App) -> Vec<i64> {
        let store = self.store.read(cx);
        let group = store.active_session().map(|s| s.group_id);
        store.sessions.iter().filter(|s| Some(s.group_id) == group).map(|s| s.id).collect()
    }

    // ---- pieces -----------------------------------------------------------------------------

    fn title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let store = self.store.read(cx);
        let s = &store.settings;
        let (sidebar_open, inspector_open, panel, pref) = (s.sidebar_open, s.inspector_open, s.sidebar_panel, s.theme);
        let active = store.active_session().map(|s| (s.id, s.title.clone(), s.running()));
        let narrow = window.viewport_size().width <= px(980.);
        let this = cx.entity().downgrade();

        let destinations: [(&str, &str, Option<SidebarPanel>, Option<Page>, &str); 6] = [
            ("Active", "square-terminal", Some(SidebarPanel::Active), None, ""),
            ("Project", "folders", Some(SidebarPanel::Project), None, ""),
            ("Open", "folder-search", None, Some(Page::Open), "  ⌘O"),
            ("Bookmark", "bookmark", Some(SidebarPanel::Bookmark), None, ""),
            ("History", "clock", Some(SidebarPanel::History), None, ""),
            ("Command", "terminal", None, Some(Page::Command), ""),
        ];
        let track = div().flex().items_center().h(px(32.)).ml_1().p(px(3.)).rounded_lg().bg(t.tab_track).children(destinations.into_iter().map(
            |(label, glyph, to_panel, to_page, keys)| {
                let on = match to_page {
                    Some(page) => self.page == Some(page),
                    None => self.page.is_none() && sidebar_open && to_panel == Some(panel),
                };
                div()
                    .id(label)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1p5()
                    .h_full()
                    .rounded_md()
                    .text_size(fs(13.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .map(|el| {
                        if on {
                            el.px(px(10.)).bg(t.tab_on).text_color(t.text).font_weight(gpui::FontWeight::MEDIUM).child(icon(glyph).size_4()).child(label)
                        } else {
                            el.w(px(28.)).text_color(t.muted).hover(|s| s.text_color(t.text)).child(icon(glyph).size_4()).tooltip(tip(format!("{label}{keys}")))
                        }
                    })
                    .on_click(cx.listener(move |this, _, window, cx| match (to_panel, to_page) {
                        (Some(panel), _) => this.set_panel(panel, window, cx),
                        (_, Some(page)) => this.show_page(page, window, cx),
                        _ => {}
                    }))
            },
        ));

        let search = div()
            .id("search")
            .mx_auto()
            .flex_1()
            .min_w(px(96.))
            .max_w(px(512.))
            .h(px(32.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(t.border)
            .bg(t.bg)
            .hover(|s| s.bg(t.hover))
            .text_size(fs(13.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx)))
            .child(icon("search").size_4().text_color(t.faint))
            .child(match &active {
                Some((_, title, _)) => div().flex_1().truncate().font_weight(gpui::FontWeight::MEDIUM).text_color(t.text).child(title.clone()),
                None => div().flex_1().text_color(t.faint).child("Search commands"),
            })
            .when(!narrow, |el| el.child(kbd("⌘P", t)));

        let mut right = div().flex().items_center().gap(px(2.));
        if let Some((id, _, running)) = active {
            let pinned = self.is_bookmarked(id);
            right = right
                .child(if running {
                    bar_button("interrupt", "square", "Interrupt (Ctrl-C)", t).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(session) = this.store.read(cx).session(id) {
                            session.interrupt();
                        }
                    }))
                } else {
                    bar_button("restart", "play", "Restart terminal  ⌘R", t)
                        .text_color(t.text)
                        .on_click(cx.listener(move |this, _, window, cx| this.restart(id, window, cx)))
                })
                .child(
                    bar_button("bookmark", "star", if pinned { "Remove bookmark  ⌘D" } else { "Add bookmark  ⌘D" }, t)
                        .when(pinned, |el| el.bg(t.brand).text_color(t.brand_on))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_bookmark(id, cx))),
                )
                .child(
                    div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(
                        Button::new("more")
                            .ghost()
                            .small()
                            .icon(icon("ellipsis"))
                            .tooltip("Terminal menu")
                            .dropdown_menu(terminal_menu(this.clone(), id, false)),
                    ),
                )
                .child(div().w(px(1.)).h_4().mx_1().bg(t.border));
        }
        let (theme_icon, theme_now, theme_next) = match pref {
            ThemePref::System => ("monitor", "system", "light"),
            ThemePref::Light => ("sun", "light", "dark"),
            ThemePref::Dark => ("moon", "dark", "system"),
        };
        right = right
            .child(
                bar_button("theme", theme_icon, &format!("Theme: {theme_now} — click for {theme_next}"), t)
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_theme(cx))),
            )
            .child(bar_button("settings", "settings", "Settings  ⌘,", t).on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))))
            .child(
                bar_button("inspector", "panel-right", "Right panel  ⌘I", t)
                    .when(inspector_open, |el| el.text_color(t.text))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx))),
            );

        TitleBar::new().h(px(44.)).pr_2().gap_1().bg(t.sunken).border_color(t.border).child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap_1()
                .child(
                    bar_button("sidebar", "panel-left", "Sidebar  ⌘B", t)
                        .when(sidebar_open, |el| el.text_color(t.text))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                )
                .child(
                    bar_button("back", "chevron-left", "Back", t)
                        .when(self.past.is_empty(), |el| el.opacity(0.35))
                        .on_click(cx.listener(|this, _, window, cx| this.go_back(false, window, cx))),
                )
                .child(
                    bar_button("forward", "chevron-right", "Forward", t)
                        .when(self.future.is_empty(), |el| el.opacity(0.35))
                        .on_click(cx.listener(|this, _, window, cx| this.go_back(true, window, cx))),
                )
                .child({
                    let this = cx.entity().downgrade();
                    div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(Button::new("add").ghost().small().icon(icon("plus")).tooltip("Add").dropdown_menu(
                        move |menu, _, _| {
                            menu.min_w(px(200.))
                                .item(item(&this, "Add group  ⌘N", |this, window, cx| this.new_group(window, cx)).icon(icon("plus")))
                                .item(item(&this, "Add project", |this, window, cx| this.add_project(window, cx)).icon(icon("folders")))
                                .item(item(&this, "Add folder…", |this, window, cx| this.open_import(None, window, cx)).icon(icon("folder-plus")))
                        },
                    ))
                })
                .child(div().w(px(1.)).h_4().bg(t.border))
                .child(track)
                .child(search)
                .child(right),
        )
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.update_settings(cx, |s| s.sidebar_open = !s.sidebar_open));
    }

    pub fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Some(page);
        match page {
            Page::Open => self.open_page.update(cx, |open, cx| open.shown(None, window, cx)),
            Page::Command => {
                let project = self.active_project;
                self.command_page.update(cx, |page, cx| page.open(project, window, cx));
            }
        }
        cx.notify();
    }

    /// The Open page with a project already chosen as the place folders get filed.
    pub fn open_for_project(&mut self, project: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Some(Page::Open);
        self.open_page.update(cx, |open, cx| open.shown(Some(project), window, cx));
        cx.notify();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        settings_view::open(self.store.clone(), window, cx);
    }

    pub fn open_import(&mut self, target: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        import::open(self.store.clone(), target, self.active_project, window, cx);
    }

    fn tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let store = self.store.read(cx);
        let active = store.active;
        let group = store.active_session().map(|s| s.group_id);
        let mark_of = |s: &crate::session::Session| s.project_id.and_then(|id| store.project(id)).map(|p| (project_icon(p.icon.as_deref()), project_color(p, t)));
        let rows: Vec<_> = store
            .sessions
            .iter()
            .filter(|s| Some(s.group_id) == group)
            .map(|s| (s.id, s.title.clone(), mark_of(s), if self.unread.contains(&s.id) { t.brand } else { status_color(s.exit_code, t) }, s.running()))
            .collect();
        let this = cx.entity().downgrade();

        let tabs = rows.into_iter().enumerate().map(|(index, (id, title, mark, status, running))| {
            let on = active == Some(id);
            let field = self.rename_field(RenameTarget::Terminal(id), cx);
            let dragged = SharedString::from(title.clone());
            div()
                .id(("tab", id as u64))
                .group("tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .h(px(28.))
                .pl_2()
                .pr_1()
                .rounded_md()
                .text_size(fs(12.))
                .border_1()
                // Drag it to reorder the strip; drop one here and it slides in to the left.
                .on_drag(DragTab { id, label: dragged }, |drag, _, _, cx| ghost(&drag.label, cx))
                // Where it will land: a straight line in the gap, hung on the tab as its
                // own element. Not a left border — a border follows `rounded_md` and
                // becomes a crescent at both ends — and not a glow on the tab underneath,
                // which reads as "swap with this one" rather than "slide in here".
                .child(drop_line_x(t))
                .on_drop(cx.listener(move |this, drag: &DragTab, _, cx| {
                    let dropped = drag.id;
                    if let Some(group) = group {
                        this.store.update(cx, |store, cx| store.place_tab(dropped, group, Some(id), cx));
                    }
                }))
                .map(|el| if on { el.bg(t.tab_on).border_color(t.border).text_color(t.text) } else { el.border_color(gpui::transparent_black()).text_color(t.muted).hover(|s| s.bg(t.hover)) })
                .child(dot(status))
                .when(index < 9, |el| el.child(div().text_size(fs(9.)).text_color(t.faint).child(format!("⌘{}", index + 1))))
                .when_some(mark, |el, (glyph, color)| el.child(icon(glyph).size_3().text_color(color)))
                .child(match field {
                    Some(field) => div().w(px(112.)).child(field),
                    None => div().max_w(px(160.)).truncate().child(title.clone()),
                })
                .when(!running, |el| {
                    el.child(row_button(("tab-restart", id as u64), "play", "Restart", t).on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.restart(id, window, cx);
                    })))
                    .pr(px(22.))
                })
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if event.click_count() >= 2 {
                        this.start_rename(RenameTarget::Terminal(id), window, cx);
                    } else {
                        this.select(id, window, cx);
                    }
                }))
                .child(
                    div()
                        .absolute()
                        .right(px(2.))
                        .flex()
                        .items_center()
                        .child(row_button(("tab-close", id as u64), "x", "Close", t).bg(t.hover).invisible().group_hover("tab", |s| s.visible()).on_click(cx.listener(
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close(id, cx);
                            },
                        ))),
                )
                .context_menu(terminal_menu(this.clone(), id, true))
        });
        // Built before the strip is: the rows' listeners hold `cx`, and the strip wants its
        // own drop listener.
        let tabs: Vec<_> = tabs.collect();

        div()
            .id("tab-bar")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(36.))
            // The empty space past the last tab is a target too, or there would be no way
            // to drop a tab at the end of the strip.
            .on_drop(cx.listener(move |this, drag: &DragTab, _, cx| {
                let dropped = drag.id;
                if let Some(group) = group {
                    this.store.update(cx, |store, cx| store.place_tab(dropped, group, None, cx));
                }
            }))
            .px(px(6.))
            .bg(t.sunken)
            .border_b_1()
            .border_color(t.border)
            .overflow_x_scroll()
            .children(tabs)
            .child(
                div()
                    .id("new-tab")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded_md()
                    .text_color(t.muted)
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .child(icon("plus").size(px(14.)))
                    .tooltip(tip("New terminal  ⌘T"))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_terminal(this.active_project, None, window, cx))),
            )
    }

    fn pane(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let active = self.store.read(cx).active;
        let search = active.and_then(|id| self.views.get(&id)).and_then(|v| v.read(cx).search.as_ref().map(|s| (s.count(), s.current)));
        let find = self.find_open.then(|| {
            let count = match search {
                Some((0, _)) | None => "0/0".to_string(),
                Some((n, current)) => format!("{}/{n}", current + 1),
            };
            div()
                .absolute()
                .top_2()
                .right_3()
                .flex()
                .items_center()
                .gap_1()
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(t.border)
                .bg(t.raised)
                .shadow_md()
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_find(window, cx);
                    }
                }))
                .child(div().w(px(224.)).child(Input::new(&self.find).xsmall()))
                .child(div().px_1().text_size(fs(11.)).text_color(t.faint).child(count))
                .child(row_button("find-prev", "chevron-up", "Previous", t).on_click(cx.listener(|this, _, _, cx| this.with_active_view(cx, |v, cx| v.find_step(false, cx)))))
                .child(row_button("find-next", "chevron-down", "Next", t).on_click(cx.listener(|this, _, _, cx| this.with_active_view(cx, |v, cx| v.find_step(true, cx)))))
                .child(row_button("find-close", "x", "Close", t).on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))))
        });
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .bg(gpui::rgb(crate::palette::background()))
            .map(|el| match active.and_then(|id| self.views.get(&id)) {
                // Only the terminal on screen is in the tree. The others keep their PTY and
                // their grid; with no element they are never measured, painted or woken.
                Some(view) => el.child(div().size_full().pt_1().child(view.clone())),
                None => el.child(
                    div().size_full().flex().items_center().justify_center().gap_1p5().text_size(fs(14.)).text_color(t.faint).child("Press").child(kbd("⌘T", t)).child("for a new terminal."),
                ),
            })
            .children(find)
    }

    fn status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let store = self.store.read(cx);
        let (running, total) = (store.sessions.iter().filter(|s| s.running()).count(), store.sessions.len());
        let mut bar = div().flex().flex_none().items_center().gap_3().h(px(28.)).px_3().bg(t.sunken).border_t_1().border_color(t.border).text_size(fs(11.)).text_color(t.muted);
        match store.active_session() {
            None => bar = bar.child("No active terminal").child(div().flex_1()),
            Some(session) => {
                let project = session.project_id.and_then(|id| store.project(id));
                bar = bar.child(dot(status_color(session.exit_code, t)));
                if let Some(project) = project {
                    let color = project_color(project, t);
                    bar = bar.child(
                        div().flex().items_center().gap_1().text_color(color).child(icon(project_icon(project.icon.as_deref())).size_3()).child(project.name.clone()),
                    );
                }
                bar = bar.child(div().truncate().child(crate::paths::tilde(&session.cwd)));
                let folder = project.and_then(|p| p.folders.iter().filter(|f| session.cwd.starts_with(&f.path)).max_by_key(|f| f.path.len()));
                if let Some(git) = folder.and_then(|f| store.git.get(&f.path))
                    && let Some(branch) = &git.branch
                {
                    bar = bar.child(
                        div().flex().items_center().gap_1().child(icon("git-branch").size_3()).child(format!("{branch}{}", if git.dirty { "*" } else { "" })),
                    );
                }
                if let Some(project) = project {
                    bar = bar.children(store.ports.of(project.id).into_iter().map(|port| port_chip(port, t)));
                }
                bar = bar.child(div().flex_1()).child(match (session.running(), session.exit_code) {
                    (true, _) => format!("pid {}", session.pid.unwrap_or(0)),
                    (false, Some(code)) => format!("exited {code}"),
                    (false, None) => "exited —".to_string(),
                });
            }
        }
        bar.child(format!("{running}/{total} running"))
    }

    fn handle(&self, which: Resize, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let dragging = self.resizing.is_some_and(|(w, _)| w == which);
        let (label, default) = match which {
            Resize::Sidebar => ("Sidebar width — drag, double-click to reset", SIDEBAR.2),
            Resize::Inspector => ("Right panel width — drag, double-click to reset", INSPECTOR.2),
        };
        div()
            .id(match which {
                Resize::Sidebar => "resize-sidebar",
                Resize::Inspector => "resize-inspector",
            })
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(9.))
            .map(|el| if which == Resize::Sidebar { el.right(px(-4.)) } else { el.left(px(-4.)) })
            .flex()
            .justify_center()
            .cursor_col_resize()
            .child(div().w(px(1.)).h_full().when(dragging, |el| el.bg(t.brand)))
            .hover(|s| s.bg(t.brand.opacity(0.25)))
            .tooltip(tip(label))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        this.resizing = None;
                        this.set_width(which, default, cx);
                    } else {
                        this.resizing = Some((which, this.width(which, cx)));
                        cx.notify();
                    }
                }),
            )
    }

    fn width(&self, which: Resize, cx: &App) -> f32 {
        if let Some((w, width)) = self.resizing
            && w == which
        {
            return width;
        }
        let s = &self.store.read(cx).settings;
        match which {
            Resize::Sidebar => s.sidebar_width.clamp(SIDEBAR.0, SIDEBAR.1),
            Resize::Inspector => s.inspector_width.clamp(INSPECTOR.0, INSPECTOR.1),
        }
    }

    fn set_width(&mut self, which: Resize, width: f32, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.update_settings(cx, |s| match which {
                Resize::Sidebar => s.sidebar_width = width,
                Resize::Inspector => s.inspector_width = width,
            })
        });
        cx.notify();
    }

    fn drag(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((which, _)) = self.resizing else { return };
        if !event.dragging() {
            return self.drop_resize(cx);
        }
        let x = f32::from(event.position.x);
        let width = match which {
            Resize::Sidebar => x.clamp(SIDEBAR.0, SIDEBAR.1),
            Resize::Inspector => (f32::from(window.viewport_size().width) - x).clamp(INSPECTOR.0, INSPECTOR.1),
        };
        self.resizing = Some((which, width));
        cx.notify();
    }

    /// Saved once, on release: a drag is hundreds of moves and one decision.
    fn drop_resize(&mut self, cx: &mut Context<Self>) {
        if let Some((which, width)) = self.resizing.take() {
            self.set_width(which, width, cx);
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let (sidebar_open, inspector_open, weight) = {
            let s = &self.store.read(cx).settings;
            (s.sidebar_open, s.inspector_open, s.ui_font_weight)
        };
        let on_page = self.page.is_some();
        let body = match self.page {
            Some(Page::Open) => div().flex_1().min_h_0().child(self.open_page.clone()),
            Some(Page::Command) => div().flex_1().min_h_0().child(self.command_page.clone()),
            None => div()
                .flex()
                .flex_1()
                .min_h_0()
                .when(sidebar_open, |el| {
                    let width = self.width(Resize::Sidebar, cx);
                    el.child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(width))
                            .h_full()
                            .bg(t.sunken)
                            .border_r_1()
                            .border_color(t.border)
                            .child(self.sidebar(window, cx))
                            .child(self.handle(Resize::Sidebar, cx)),
                    )
                })
                .child(div().flex().flex_col().flex_1().min_w_0().child(self.tab_bar(cx)).child(self.pane(cx)))
                .when(inspector_open, |el| {
                    let width = self.width(Resize::Inspector, cx);
                    el.child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(width))
                            .h_full()
                            .bg(t.sunken)
                            .border_l_1()
                            .border_color(t.border)
                            .child(self.inspector(cx))
                            .child(self.handle(Resize::Inspector, cx)),
                    )
                }),
        };
        div()
            .id("workspace")
            .track_focus(&self.focus)
            .key_context("Workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .font_weight(gpui::FontWeight(weight.clamp(300., 600.)))
            .capture_key_down(cx.listener(Self::digit_keys))
            .on_key_down(cx.listener(Self::stray_key))
            .on_mouse_move(cx.listener(Self::drag))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.drop_resize(cx)))
            .on_action(cx.listener(|this, _: &NewTerminal, window, cx| this.open_terminal(this.active_project, None, window, cx)))
            .on_action(cx.listener(|this, _: &NewGroup, window, cx| this.new_group(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTerminal, _, cx| {
                if let Some(id) = this.store.read(cx).active {
                    this.close(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RestartTerminal, window, cx| {
                if let Some(id) = this.store.read(cx).active {
                    this.restart(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PinTerminal, _, cx| {
                if let Some(id) = this.store.read(cx).active {
                    this.toggle_bookmark(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CommandHistory, window, cx| this.open_palette(window, cx)))
            .on_action(cx.listener(move |this, _: &FindInTerminal, window, cx| {
                if !on_page {
                    this.open_find(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleInspector, _, cx| this.toggle_inspector(cx)))
            .on_action(cx.listener(|this, _: &OpenFolder, window, cx| match this.page {
                Some(_) => this.show_terminal(window, cx),
                None => this.show_page(Page::Open, window, cx),
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)))
            .child(self.title_bar(window, cx))
            .child(body)
            .child(self.status_bar(cx))
    }
}

// ---- shared bits --------------------------------------------------------------------------

fn filter_placeholder(panel: SidebarPanel) -> &'static str {
    match panel {
        SidebarPanel::Active => "Search groups…",
        SidebarPanel::Project => "Search projects…",
        SidebarPanel::Bookmark => "Search bookmarks…",
        SidebarPanel::History => "Search tabs…",
    }
}

/// What a drag carries.
///
/// A type per kind, because the type *is* the filter: `on_drop::<DragTab>` never sees a
/// project go past, so no row has to check at runtime what was dropped on it — and the rail
/// ignores anything dragged in from outside the app.
pub struct DragTab {
    pub id: i64,
    pub label: SharedString,
}

pub struct DragProject {
    pub id: i64,
    pub label: SharedString,
}

pub struct DragGroup {
    pub id: i64,
    pub label: SharedString,
}

/// What follows the cursor while dragging: the row's name, nothing else. The row itself
/// stays where it is until the drop, so the list never rearranges under the pointer.
pub struct DragGhost(pub SharedString);

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(t.tab_on)
            .border_1()
            .border_color(t.border)
            .text_size(fs(12.))
            .text_color(t.text)
            .child(self.0.clone())
    }
}

pub fn ghost(drag: &SharedString, cx: &mut App) -> Entity<DragGhost> {
    let label = drag.clone();
    cx.new(|_| DragGhost(label))
}

/// The insertion marker, as its own element so no `border_radius` can bend it: invisible
/// until something of its kind is dragged over the row it hangs in.
///
/// `group_drag_over` rather than `drag_over` precisely because it is a child — the style
/// answers to the row's hitbox, not to this two-pixel sliver's.
pub fn drop_line_x(t: Tok) -> Div {
    div()
        .absolute()
        .left(px(-3.))
        .top_0()
        .bottom_0()
        .w(px(2.))
        .group_drag_over::<DragTab>("tab", move |style| style.bg(t.brand))
}

/// The same line for a list that runs downwards: across the top edge of the row.
pub fn drop_line_y<S: 'static>(t: Tok) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(-1.))
        .h(px(2.))
        .group_drag_over::<S>("row", move |style| style.bg(t.brand))
}

pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

pub fn kbd(keys: &str, t: Tok) -> Div {
    div().px_1().rounded_sm().border_1().border_color(t.border).text_size(fs(11.)).text_color(t.faint).child(keys.to_string())
}

pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(6.)).rounded_full().bg(color)
}

/// Green while it runs, red when it exited with an error, grey when it just ended.
pub fn status_color(exit: Option<i32>, t: Tok) -> Hsla {
    match exit {
        None => t.ok,
        Some(0) => t.faint,
        Some(_) => t.danger,
    }
}

pub fn project_color(project: &Project, t: Tok) -> Hsla {
    project.color.as_deref().and_then(theme::parse_hex).unwrap_or(t.muted)
}

/// The square with a project's icon in its colour.
pub fn project_mark(project: &Project, t: Tok) -> Div {
    let color = project_color(project, t);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(20.))
        .rounded_md()
        .bg(color.opacity(0.12))
        .text_color(color)
        .child(icon(project_icon(project.icon.as_deref())).size_3())
}

fn bar_button(id: &'static str, glyph: &str, label: &str, t: Tok) -> Stateful<Div> {
    div()
        .id(id)
        .p(px(6.))
        .rounded_md()
        .text_color(t.faint)
        .hover(|s| s.bg(t.hover))
        .child(icon(glyph).size_4())
        .tooltip(tip(label.to_string()))
        // The bar under it drags the window on mouse down; a button is not a handle.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// The small icon buttons inside rows and tabs.
pub fn row_button(id: impl Into<gpui::ElementId>, glyph: &str, label: &str, t: Tok) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(20.))
        .rounded_sm()
        .text_color(t.faint)
        .hover(|s| s.bg(t.active).text_color(t.text))
        .child(icon(glyph).size_3())
        .tooltip(tip(label.to_string()))
}

pub fn port_chip(port: u16, t: Tok) -> Stateful<Div> {
    div()
        .id(("port", port as u64))
        .px_1()
        .rounded_sm()
        .border_1()
        .border_color(t.border)
        .text_size(fs(10.))
        .hover(|s| s.bg(t.hover).text_color(t.text))
        .child(format!(":{port}"))
        .on_click(move |_, _, cx| cx.open_url(&format!("http://localhost:{port}")))
}

/// A menu item that runs on the view that built the menu.
pub fn item<T: 'static>(this: &WeakEntity<T>, label: impl Into<SharedString>, run: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static) -> PopupMenuItem {
    let this = this.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = this.update(cx, |this, cx| run(this, window, cx));
    })
}

/// The terminal's own menu: on the title bar for the one on screen, on right-click for any tab.
pub fn terminal_menu(this: WeakEntity<Workspace>, id: i64, with_rename: bool) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, window, cx| {
        let Some(workspace) = this.upgrade() else { return menu };
        let store = workspace.read(cx).store.read(cx);
        let Some(session) = store.session(id) else { return menu };
        let (cwd, project, group, running) = (session.cwd.clone(), session.project_id, session.group_id, session.running());
        let total = store.sessions.iter().filter(|s| s.group_id == group).count();
        let groups: Vec<(i64, String)> = store.groups.iter().map(|g| (g.id, store.group_name(g.id))).collect();
        let regrouping = this.clone();
        let projects: Vec<(i64, String)> = store.projects.iter().map(|p| (p.id, p.name.clone())).collect();
        let (cwd_new, cwd_copy, cwd_reveal) = (cwd.clone(), cwd.clone(), cwd);
        let moving = this.clone();
        menu.min_w(px(224.))
            .item(item(&this, "New terminal in this folder", move |this, window, cx| this.open_terminal_at(project, &cwd_new, "", window, cx)))
            .item(item(&this, "Restart  ⌘R", move |this, window, cx| this.restart(id, window, cx)))
            .item(item(&this, "Clear screen", move |this, _, cx| {
                if let Some(view) = this.views.get(&id) {
                    view.update(cx, |view, cx| view.clear_screen(cx));
                }
            }))
            .when(with_rename, |menu| menu.item(item(&this, "Rename…", move |this, window, cx| this.start_rename(RenameTarget::Terminal(id), window, cx))))
            .separator()
            .item(PopupMenuItem::new("Copy path").on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(cwd_copy.clone()))))
            .item(PopupMenuItem::new("Reveal in Finder").on_click(move |_, _, cx| cx.reveal_path(std::path::Path::new(&cwd_reveal))))
            .separator()
            .submenu("Move to group", window, cx, move |menu, _, _| {
                let to = |target: Option<i64>, label: String| {
                    item(&regrouping, label, move |this, _, cx| this.store.update(cx, |store, cx| store.move_to_group(id, target, cx))).checked(Some(group) == target)
                };
                groups.iter().fold(menu, |menu, (id, name)| menu.item(to(Some(*id), name.clone()))).separator().item(to(None, "New group".into()).disabled(total < 2))
            })
            .submenu("Move to project", window, cx, move |menu, _, _| {
                let to = |target: Option<i64>, label: String| {
                    item(&moving, label, move |this, _, cx| this.store.update(cx, |store, cx| store.move_terminal(id, target, cx))).checked(project == target)
                };
                projects.iter().fold(menu.item(to(None, "No project".into())), |menu, (id, name)| menu.item(to(Some(*id), name.clone())))
            })
            .separator()
            .when(running, |menu| {
                menu.item(item(&this, "Stop process", move |this, _, cx| {
                    if let Some(session) = this.store.read(cx).session(id) {
                        session.kill(libc::SIGTERM);
                    }
                }))
            })
            .item(item(&this, "Close terminal  ⌘W", move |this, _, cx| this.close(id, cx)))
            .item(
                item(&this, "Close other terminals", move |this, _, cx| {
                    let others: Vec<i64> = this.store.read(cx).sessions.iter().filter(|s| s.group_id == group && s.id != id).map(|s| s.id).collect();
                    others.into_iter().for_each(|other| this.close(other, cx));
                })
                .disabled(total < 2),
            )
            .item(item(&this, "Close all terminals", move |this, _, cx| {
                let all: Vec<i64> = this.store.read(cx).sessions.iter().filter(|s| s.group_id == group).map(|s| s.id).collect();
                all.into_iter().for_each(|other| this.close(other, cx));
            }))
    }
}
