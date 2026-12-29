//! The one owner of the database and of every live PTY.
//!
//! Everything the UI does goes through here, on the main thread. The session threads only
//! report; this is where a report becomes a row, a notification, or a repaint.

use crate::history::{self, Finished};
use crate::hook::HookEvent;
use crate::projects::{self, Group, Ports, Preset, Project};
use crate::session::{self, Event, Session, Spawn, title_for};
use crate::settings::Settings;
use crate::{db, hook, paths};
use gpui::{App, AppContext as _, AsyncApp, ClipboardItem, Context, EventEmitter, WeakEntity};
use regex::Regex;
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A preset step that never prints what it was told to wait for must not hold up the rest:
/// a preset that stalls forever because a regex was one character off is worse than one
/// that starts the frontend a little early.
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);

pub enum StoreEvent {
    /// This session's grid changed. Only the view showing it cares.
    Wakeup(i64),
    Opened(i64),
    /// A session left the list (closed, or replaced by a restart).
    Removed(i64),
    /// A command worth mentioning has finished. Whether it becomes a toast, a system
    /// notification or nothing is the window's call: only it knows if anyone is looking.
    Finished { session: i64, title: String, body: String, failed: bool },
    Error(String),
    /// A newer version is downloaded and verified; it takes over at the next quit.
    UpdateReady(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GitInfo {
    pub branch: Option<String>,
    pub dirty: bool,
}

pub struct Store {
    pub conn: Connection,
    pub dir: PathBuf,
    pub settings: Settings,
    pub projects: Vec<Project>,
    pub presets: Vec<Preset>,
    /// The sidebar rows. A session's `group_id` says which one's tab strip it is on.
    pub groups: Vec<Group>,
    /// In the order they were opened. An exited session stays until it is closed: its exit
    /// code is why you are looking at it.
    pub sessions: Vec<Session>,
    pub active: Option<i64>,
    pub ports: Ports,
    pub git: HashMap<String, GitInfo>,
    events: session::Sender,
    git_checked: Option<Instant>,
}

impl EventEmitter<StoreEvent> for Store {}

impl Store {
    pub fn new(cx: &mut Context<Self>) -> anyhow::Result<Self> {
        let dir = paths::store_dir();
        let mut conn = db::open(&dir.join("terminal.db"))?;
        db::close_stale_tabs(&conn);
        hook::install(&dir)?;
        history::seed_from_zsh_history(&mut conn);

        let (events, rx) = async_channel::unbounded();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok((id, event)) = rx.recv().await {
                if this.update(cx, |store, cx| store.on_event(id, event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut store = Store {
            settings: db::load_settings(&conn),
            projects: Vec::new(),
            presets: Vec::new(),
            groups: Vec::new(),
            sessions: Vec::new(),
            active: None,
            ports: Ports::default(),
            git: HashMap::new(),
            conn,
            dir,
            events,
            git_checked: None,
        };
        store.restore();
        store.watch_updates(cx);
        store.reload();
        store.refresh_git(cx);
        Ok(store)
    }

    /// Looks for a release at launch and every six hours after. Failures are silent on
    /// purpose: being offline is not something to raise a toast about.
    fn watch_updates(&self, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                let Ok(wanted) = this.read_with(cx, |store, _| store.settings.auto_update) else { break };
                if wanted {
                    let dir = dir.clone();
                    let found = cx.background_executor().spawn(async move { crate::update::stage(&dir) }).await;
                    match found {
                        Ok(Some(version)) => {
                            let _ = this.update(cx, |_, cx| cx.emit(StoreEvent::UpdateReady(version)));
                            break;
                        }
                        Ok(None) => {}
                        Err(error) => eprintln!("update check: {error}"),
                    }
                }
                cx.background_executor().timer(Duration::from_secs(6 * 60 * 60)).await;
            }
        })
        .detach();
    }

    /// Re-reads what the database owns. Called after every mutation instead of patching the
    /// cached lists by hand — two small queries, and the lists cannot drift from the rows.
    fn reload(&mut self) {
        self.projects = projects::list_projects(&self.conn);
        self.presets = projects::list_presets(&self.conn);
        projects::prune_groups(&self.conn);
        self.groups = projects::list_groups(&self.conn);
    }

    /// Brings back the groups and tabs that were open at the last quit: same ids, titles
    /// and folders, fresh shells. Scrollback is not kept — a PTY dies with its process.
    // shortcut: every restored tab gets its shell at boot, spawn on first view if dozens of tabs make startup slow.
    fn restore(&mut self) {
        for (id, project, group, title, cwd) in projects::open_tabs(&self.conn) {
            // The folder may be gone since; a shell at home beats a tab that cannot start.
            let dir = if std::path::Path::new(&cwd).is_dir() { cwd.clone() } else { paths::home().to_string_lossy().into_owned() };
            match self.spawn(id, project, group, title.clone(), &dir) {
                Ok(mut session) => {
                    session.title_pinned = title != title_for(&cwd, "");
                    self.sessions.push(session);
                }
                Err(_) => projects::close_tab(&self.conn, id),
            }
        }
        let last = db::get_setting(&self.conn, "active_tab").and_then(|id| id.parse().ok());
        self.active = last.filter(|id| self.session(*id).is_some()).or(self.sessions.last().map(|s| s.id));
    }

    fn spawn(&self, id: i64, project_id: Option<i64>, group_id: i64, title: String, cwd: &str) -> anyhow::Result<Session> {
        Session::spawn(Spawn { id, project_id, group_id, title, cwd, shell: &session::default_shell(), store: &self.dir, events: self.events.clone() })
    }

    /// So the next launch opens on the same group and the same tab in it.
    fn remember_active(&mut self) {
        let Some((id, group)) = self.active_session().map(|s| (s.id, s.group_id)) else { return };
        if let Some(g) = self.groups.iter_mut().find(|g| g.id == group) {
            g.active_tab = Some(id);
        }
        let _ = self.conn.execute("UPDATE grp SET active_tab = ?1 WHERE id = ?2", params![id, group]);
        db::set_setting(&self.conn, "active_tab", &id.to_string());
    }

    /// The tab a group shows when it is picked: the one last looked at, else its first.
    pub fn group_tab(&self, group: i64) -> Option<i64> {
        let remembered = self.groups.iter().find(|g| g.id == group).and_then(|g| g.active_tab);
        remembered
            .filter(|id| self.session(*id).is_some_and(|s| s.group_id == group))
            .or_else(|| self.sessions.iter().find(|s| s.group_id == group).map(|s| s.id))
    }

    /// Unnamed, a group goes by the terminal it would show.
    pub fn group_name(&self, group: i64) -> String {
        let named = self.groups.iter().find(|g| g.id == group).and_then(|g| g.name.clone());
        named.or_else(|| self.group_tab(group).and_then(|id| self.session(id)).map(|s| s.title.clone())).unwrap_or_default()
    }

    pub fn activate_group(&mut self, group: i64, cx: &mut Context<Self>) {
        if let Some(id) = self.group_tab(group) {
            self.activate(id, cx);
        }
    }

    /// Blank takes the name away again, back to following the terminal's title.
    pub fn rename_group(&mut self, group: i64, name: &str, cx: &mut Context<Self>) {
        let name = Some(name.trim()).filter(|n| !n.is_empty());
        let _ = self.conn.execute("UPDATE grp SET name = ?1 WHERE id = ?2", params![name, group]);
        self.changed(cx);
    }

    pub fn close_group(&mut self, group: i64, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.sessions.iter().filter(|s| s.group_id == group).map(|s| s.id).collect();
        for id in ids {
            self.close_terminal(id, cx);
        }
    }

    /// Files a running terminal under another group — `None` starts a new one around it.
    pub fn move_to_group(&mut self, id: i64, group: Option<i64>, cx: &mut Context<Self>) {
        let Some(group) = group.or_else(|| self.report(projects::create_group(&self.conn, None), cx)) else { return };
        let Some(session) = self.session_mut(id) else { return };
        session.group_id = group;
        let _ = self.conn.execute("UPDATE tab SET grp_id = ?1 WHERE id = ?2", params![group, id]);
        self.reload();
        self.remember_active();
        cx.notify();
    }

    pub fn session(&self, id: i64) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn session_mut(&mut self, id: i64) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    pub fn active_session(&self) -> Option<&Session> {
        self.session(self.active?)
    }

    pub fn project(&self, id: i64) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn sessions_of(&self, project_id: Option<i64>) -> impl Iterator<Item = &Session> {
        self.sessions.iter().filter(move |s| s.project_id == project_id)
    }

    // ---- reports from the session threads ----------------------------------------------

    fn on_event(&mut self, id: i64, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Wakeup => cx.emit(StoreEvent::Wakeup(id)),
            Event::Clipboard(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Event::Ports(found) => {
                if let Some(project) = self.session(id).and_then(|s| s.project_id)
                    && self.ports.add(project, &found)
                {
                    cx.notify();
                }
            }
            Event::Exit(code) => {
                if let Some(session) = self.session_mut(id) {
                    session.exit_code = Some(code);
                    session.pending = None;
                    cx.emit(StoreEvent::Wakeup(id));
                    cx.notify();
                }
            }
            Event::Hook(HookEvent::Cmd(text)) => {
                let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
                let session = &mut self.sessions[index];
                session.pending = history::record_command(&self.conn, session.project_id, &session.cwd, &text);
            }
            Event::Hook(HookEvent::Exit(code)) => {
                let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
                let session = &mut self.sessions[index];
                let Some(done) = history::record_exit(&self.conn, &mut session.pending, code) else { return };
                let title = session.title.clone();
                self.announce(id, &title, done, cx);
                // The history lists on screen are now one command behind.
                cx.notify();
                // A command just ran, so the tree may have changed under it.
                self.refresh_git(cx);
            }
            Event::Hook(HookEvent::Cwd(path)) => {
                let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
                let session = &mut self.sessions[index];
                if session.cwd == path {
                    return;
                }
                session.cwd = path;
                // A title the reader typed outranks the folder: a `cd` undoing the rename
                // is the rename silently expiring.
                if !session.title_pinned {
                    session.title = title_for(&session.cwd, "");
                }
                projects::update_tab(&self.conn, id, session.project_id, &session.title, &session.cwd);
                cx.notify();
            }
        }
    }

    /// The tab's title stands in for the project: "which of the six terminals was that" is
    /// the first thing anyone asks of a notification that arrives while they are elsewhere.
    fn announce(&mut self, session: i64, tab: &str, done: Finished, cx: &mut Context<Self>) {
        if !history::should_notify(&done, &self.settings) {
            return;
        }
        let failed = done.code != 0;
        let mut text: String = done.text.chars().take(59).collect();
        if text.len() < done.text.len() {
            text.push('…');
        }
        let took = history::format_duration(done.ms);
        cx.emit(StoreEvent::Finished {
            session,
            title: format!("{} {text}", if failed { '✗' } else { '✓' }),
            body: if failed { format!("Exited {} after {took} · {tab}", done.code) } else { format!("Finished in {took} · {tab}") },
            failed,
        });
    }

    // ---- terminals ---------------------------------------------------------------------

    /// `group: None` opens a new group around the terminal.
    pub fn open_terminal(&mut self, project_id: Option<i64>, group: Option<i64>, cwd: &str, title: &str, cx: &mut Context<Self>) -> Option<i64> {
        let group = group.or_else(|| self.report(projects::create_group(&self.conn, None), cx))?;
        let cwd = if cwd.is_empty() { paths::home().to_string_lossy().into_owned() } else { cwd.to_string() };
        let shown = title_for(&cwd, title);
        let opened = projects::open_tab(&self.conn, project_id, group, &shown, &cwd)
            .and_then(|id| self.spawn(id, project_id, group, shown, &cwd).inspect_err(|_| projects::delete_tab(&self.conn, id)));
        match opened {
            Ok(mut session) => {
                session.title_pinned = !title.trim().is_empty();
                let id = session.id;
                self.sessions.push(session);
                self.active = Some(id);
                self.reload();
                self.remember_active();
                cx.emit(StoreEvent::Opened(id));
                cx.notify();
                Some(id)
            }
            Err(error) => {
                self.reload();
                cx.emit(StoreEvent::Error(format!("Could not start a terminal: {error}")));
                None
            }
        }
    }

    pub fn close_terminal(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
        let mut session = self.sessions.remove(index);
        session.close();
        projects::close_tab(&self.conn, id);
        if self.active == Some(id) {
            // Stay in the group while it has a tab; its last one gone, land on the tab the
            // neighbouring group was showing.
            let group = session.group_id;
            let near = |range: &[Session]| range.iter().rev().find(|s| s.group_id == group).map(|s| s.id);
            self.active = near(&self.sessions[..index])
                .or_else(|| self.sessions[index..].iter().find(|s| s.group_id == group).map(|s| s.id))
                .or_else(|| self.sessions.get(index.saturating_sub(1)).or(self.sessions.first()).and_then(|s| self.group_tab(s.group_id)));
        }
        self.reload();
        self.remember_active();
        cx.emit(StoreEvent::Removed(id));
        cx.notify();
    }

    /// For a tab whose shell has exited: same folder, same project, same title — a fresh
    /// PTY under a new id, in the old tab's place.
    pub fn restart_terminal(&mut self, id: i64, cx: &mut Context<Self>) -> Option<i64> {
        let index = self.sessions.iter().position(|s| s.id == id)?;
        let old = &self.sessions[index];
        let (project, group, cwd, title) = (old.project_id, old.group_id, old.cwd.clone(), if old.title_pinned { old.title.clone() } else { String::new() });
        let new = self.open_terminal(project, Some(group), &cwd, &title, cx)?;
        let session = self.sessions.pop()?;
        let mut old = std::mem::replace(&mut self.sessions[index], session);
        old.close();
        projects::close_tab(&self.conn, id);
        cx.emit(StoreEvent::Removed(id));
        Some(new)
    }

    /// Blank means "go back to the folder name" — the same answer the tab started with, so
    /// there is no separate reset to find.
    pub fn rename_terminal(&mut self, id: i64, title: &str, cx: &mut Context<Self>) {
        let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
        let session = &mut self.sessions[index];
        session.title_pinned = !title.trim().is_empty();
        session.title = title_for(&session.cwd, title);
        projects::update_tab(&self.conn, id, session.project_id, &session.title, &session.cwd);
        cx.notify();
    }

    /// Drops a tab onto `group`, before `before` — `None` meaning the end of that strip.
    ///
    /// One method for reordering and for changing strip, because on screen they are one
    /// gesture: dragging a tab two places left is the same drag as dragging it onto another
    /// group's row, and two paths would sooner or later disagree about where it landed.
    pub fn place_tab(&mut self, id: i64, group: i64, before: Option<i64>, cx: &mut Context<Self>) {
        let Some(from) = self.sessions.iter().position(|s| s.id == id) else { return };
        if before == Some(id) {
            return;
        }
        if self.sessions[from].group_id != group {
            self.sessions[from].group_id = group;
            let _ = self.conn.execute("UPDATE tab SET grp_id = ?1 WHERE id = ?2", params![group, id]);
        }
        let session = self.sessions.remove(from);
        let rest: Vec<(i64, i64)> = self.sessions.iter().map(|s| (s.id, s.group_id)).collect();
        self.sessions.insert(drop_index(&rest, group, before), session);
        let order: Vec<i64> = self.sessions.iter().filter(|s| s.group_id == group).map(|s| s.id).collect();
        projects::reorder_tabs(&self.conn, &order);
        self.reload();
        self.remember_active();
        cx.notify();
    }

    /// The same drop, for the Active rail's rows.
    pub fn place_group(&mut self, id: i64, before: Option<i64>, cx: &mut Context<Self>) {
        if before == Some(id) {
            return;
        }
        let mut order: Vec<i64> = self.groups.iter().map(|g| g.id).collect();
        let Some(from) = order.iter().position(|g| *g == id) else { return };
        order.remove(from);
        let at = before.and_then(|b| order.iter().position(|g| *g == b)).unwrap_or(order.len());
        order.insert(at, id);
        projects::reorder_groups(&self.conn, &order);
        self.changed(cx);
    }

    /// The same drop, for the Project rail's groups.
    pub fn place_project(&mut self, id: i64, before: Option<i64>, cx: &mut Context<Self>) {
        if before == Some(id) {
            return;
        }
        let mut order: Vec<i64> = self.projects.iter().map(|p| p.id).collect();
        let Some(from) = order.iter().position(|p| *p == id) else { return };
        order.remove(from);
        let at = before.and_then(|b| order.iter().position(|p| *p == b)).unwrap_or(order.len());
        order.insert(at, id);
        projects::reorder_projects(&self.conn, &order);
        self.changed(cx);
    }

    /// Files a running terminal under a different group. The PTY does not care.
    pub fn move_terminal(&mut self, id: i64, project_id: Option<i64>, cx: &mut Context<Self>) {
        let Some(index) = self.sessions.iter().position(|s| s.id == id) else { return };
        let session = &mut self.sessions[index];
        session.project_id = project_id;
        projects::update_tab(&self.conn, id, project_id, &session.title, &session.cwd);
        cx.notify();
    }

    pub fn activate(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.active != Some(id) && self.session(id).is_some() {
            self.active = Some(id);
            self.remember_active();
            cx.notify();
        }
    }

    /// Nothing may outlive the app: a dev server left holding its port is the bug this
    /// whole process-group business exists to prevent.
    /// The tab rows stay open on purpose: they are what the next launch restores.
    pub fn shutdown(&mut self) {
        for session in &mut self.sessions {
            session.close_now();
        }
        self.sessions.clear();
    }

    // ---- projects ----------------------------------------------------------------------

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.reload();
        cx.notify();
    }

    fn report<T>(&mut self, result: anyhow::Result<T>, cx: &mut Context<Self>) -> Option<T> {
        result.inspect_err(|error| cx.emit(StoreEvent::Error(error.to_string()))).ok()
    }

    pub fn create_project(&mut self, name: &str, cx: &mut Context<Self>) -> Option<i64> {
        let id = projects::create_project(&self.conn, name);
        let id = self.report(id, cx);
        self.changed(cx);
        id
    }

    pub fn rename_project(&mut self, id: i64, name: &str, cx: &mut Context<Self>) {
        projects::rename_project(&self.conn, id, name);
        self.changed(cx);
    }

    pub fn set_project_look(&mut self, id: i64, color: Option<&str>, icon: Option<&str>, cx: &mut Context<Self>) {
        projects::set_project_look(&self.conn, id, color, icon);
        self.changed(cx);
    }

    pub fn toggle_project(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Some(project) = self.project(id) {
            projects::set_project_collapsed(&self.conn, id, !project.collapsed);
            self.changed(cx);
        }
    }

    pub fn delete_project(&mut self, id: i64, cx: &mut Context<Self>) {
        self.stop_project(id, cx);
        let result = projects::delete_project(&mut self.conn, id);
        self.report(result, cx);
        self.ports.clear(id);
        self.changed(cx);
    }

    pub fn add_folders(&mut self, project_id: Option<i64>, name: &str, paths: &[String], cx: &mut Context<Self>) -> Option<i64> {
        let result = projects::add_folders(&mut self.conn, project_id, name, paths);
        let id = self.report(result, cx);
        self.changed(cx);
        self.git_checked = None;
        self.refresh_git(cx);
        id
    }

    pub fn remove_folder(&mut self, id: i64, cx: &mut Context<Self>) {
        projects::remove_folder(&self.conn, id);
        self.changed(cx);
    }

    // ---- presets -----------------------------------------------------------------------

    /// One click, several terminals. Steps run *in sequence* and each tab appears as its
    /// step starts — the difference between the app feeling quick and feeling hung.
    pub fn run_preset(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(preset) = self.presets.iter().find(|p| p.id == id).cloned() else { return };
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let timer = |cx: &mut AsyncApp, d: Duration| cx.background_executor().timer(d);
            // One preset, one group: its terminals belong together on one tab strip.
            let mut group = None;
            for step in preset.steps {
                let opened = this.update(cx, |store, cx| {
                    let id = store.open_terminal(Some(preset.project_id), group, &step.cwd, &step.title, cx)?;
                    if group.is_none() {
                        group = store.session(id).map(|s| s.group_id);
                        store.rename_group(group?, &preset.name, cx);
                    }
                    Some(id)
                });
                let Ok(Some(session)) = opened else { continue };
                // A login shell prints its prompt before it is ready for input; a command
                // written too early lands mid-prompt and is silently dropped.
                timer(cx, Duration::from_millis(250)).await;
                let _ = this.update(cx, |store, _| {
                    if let Some(s) = store.session(session) {
                        s.write(format!("{}\r", step.command));
                    }
                });

                if let Some(pattern) = step.wait_for.as_deref().filter(|p| !p.is_empty()) {
                    match Regex::new(pattern) {
                        Err(_) => {
                            let _ = this.update(cx, |_, cx| cx.emit(StoreEvent::Error(format!("Invalid wait pattern, skipped: {pattern}"))));
                        }
                        Ok(regex) => {
                            let started = Instant::now();
                            while started.elapsed() < WAIT_TIMEOUT {
                                timer(cx, Duration::from_millis(100)).await;
                                let done = this.update(cx, |store, _| store.session(session).is_none_or(|s| !s.running() || s.output_matches(&regex)));
                                if done.unwrap_or(true) {
                                    break;
                                }
                            }
                        }
                    }
                }
                if step.wait_ms > 0 {
                    timer(cx, Duration::from_millis(step.wait_ms as u64)).await;
                }
            }
        })
        .detach();
    }

    /// Every terminal in the project, whole process groups — the Stop button.
    pub fn stop_project(&mut self, project_id: i64, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.sessions_of(Some(project_id)).map(|s| s.id).collect();
        for id in ids {
            self.close_terminal(id, cx);
        }
        self.ports.clear(project_id);
        cx.notify();
    }

    // ---- settings ----------------------------------------------------------------------

    pub fn update_settings(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings != before {
            db::save_settings(&self.conn, &self.settings);
            cx.notify();
        }
    }

    // ---- git ---------------------------------------------------------------------------

    /// Branch and dirty flag for every folder, computed off the main thread: `git status`
    /// costs a process per folder, and a few hundred of those must never sit between a
    /// keystroke and its echo. At most once every five seconds.
    pub fn refresh_git(&mut self, cx: &mut Context<Self>) {
        if self.git_checked.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) {
            return;
        }
        self.git_checked = Some(Instant::now());
        let paths: Vec<String> = self.projects.iter().flat_map(|p| p.folders.iter().map(|f| f.path.clone())).collect();
        if paths.is_empty() {
            return;
        }
        let scan = cx.background_spawn(async move {
            paths
                .into_iter()
                .map(|path| {
                    let branch = projects::git_branch(&path);
                    let dirty = branch.is_some() && projects::git_dirty(&path);
                    (path, GitInfo { branch, dirty })
                })
                .collect::<HashMap<_, _>>()
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let git = scan.await;
            let _ = this.update(cx, |store, cx| {
                if store.git != git {
                    store.git = git;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// Runs when the app quits, wherever that was asked from.
pub fn shutdown(store: &gpui::Entity<Store>, cx: &mut App) {
    store.update(cx, |store, _| store.shutdown());
}

/// Where a dropped tab lands in `rest` — the list it is inserted into, the dragged tab
/// already taken out of it, as `(id, group)` pairs.
///
/// Pure and out here because the rule is easy to get one off: `before` is the tab the
/// dropped one pushes right, and `None` means the end of *that group*, not the end of the
/// list — the strip shows one group, the list holds every group's tabs, so appending at the
/// list's end would park the tab behind another strip's and show it where nobody dropped it.
fn drop_index(rest: &[(i64, i64)], group: i64, before: Option<i64>) -> usize {
    match before.and_then(|b| rest.iter().position(|(id, _)| *id == b)) {
        Some(at) => at,
        None => rest.iter().rposition(|(_, g)| *g == group).map_or(rest.len(), |at| at + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::drop_index;

    /// Reordering fails quietly — the tab lands one place off and nothing errors.
    #[test]
    fn drops_where_it_was_dropped() {
        // Two groups in one list: tabs 1 and 2 in group 7, tab 3 in group 8.
        let rest = |without: i64| -> Vec<(i64, i64)> { [(1, 7), (2, 7), (3, 8)].into_iter().filter(|(id, _)| *id != without).collect() };

        // Dragged left, and dragged right.
        assert_eq!(drop_index(&rest(2), 7, Some(1)), 0);
        assert_eq!(drop_index(&rest(1), 7, Some(3)), 1);
        // Dropped past the last tab of its own group — not past the other group's.
        assert_eq!(drop_index(&rest(1), 7, None), 1);
        // Dropped into another group, at its end and before one of its tabs.
        assert_eq!(drop_index(&rest(3), 7, None), 2);
        assert_eq!(drop_index(&rest(3), 7, Some(1)), 0);
        // Into a group that has nothing left in the list: the end.
        assert_eq!(drop_index(&rest(3), 9, None), 2);
    }
}
