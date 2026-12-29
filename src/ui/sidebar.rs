//! The left rail's four lists and the right panel's three tabs.
//!
//! Every function here first copies what it needs out of the store, then builds elements:
//! the rows hold listeners that need `cx` mutably, so nothing may still borrow the store.

use crate::paths::{now_ms, tilde};
use crate::projects::TabEntry;
use crate::settings::{InspectorTab, SidebarPanel};
use crate::ui::theme::{self, PROJECT_COLORS, PROJECT_ICONS, Tok, fs, icon, project_icon};
use crate::ui::workspace::{
    DragGroup, DragProject, DragTab, RenameTarget, Workspace, dot, drop_line_y, ghost, item, port_chip, project_color, project_mark,
    row_button, status_color, tip,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClickEvent, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Sizable as _, StyledExt as _};

// "Manual" is the order the rail is already in — the one dragging a row writes.
const SORTS: [&[&str]; 4] = [&["Manual", "Name", "Status"], &["Manual", "Name", "Terminal count"], &["Recent", "Name"], &["Recent", "Name"]];

fn panel_index(panel: SidebarPanel) -> usize {
    match panel {
        SidebarPanel::Active => 0,
        SidebarPanel::Project => 1,
        SidebarPanel::Bookmark => 2,
        SidebarPanel::History => 3,
    }
}

/// `just now`, `5m`, `3h`, `2d` — how long ago, small enough for a row's corner.
pub fn ago(at_ms: i64, now: i64) -> String {
    let minutes = (now - at_ms).max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// One terminal as a row needs it, copied out of the store.
#[derive(Clone)]
struct Term {
    id: i64,
    title: String,
    cwd: String,
    project: Option<i64>,
    exit: Option<i32>,
    running: bool,
}

fn section(label: &str, t: Tok) -> Div {
    div().px_2().pt_2().pb_1().text_size(fs(10.)).font_semibold().text_color(t.faint).child(label.to_uppercase())
}

fn empty(text: &str, t: Tok) -> Div {
    div().px_3().py_4().text_size(fs(12.)).text_color(t.faint).child(text.to_string())
}

fn row(id: impl Into<gpui::ElementId>, on: bool, t: Tok) -> Stateful<Div> {
    div().id(id).group("row").flex().items_center().gap_2().px(px(6.)).py_1().rounded_md().map(|el| if on { el.bg(t.active) } else { el.hover(|s| s.bg(t.hover)) })
}

/// Shown on hover only — the row stays quiet until it is the one being pointed at.
fn on_hover(button: Stateful<Div>) -> Stateful<Div> {
    button.invisible().group_hover("row", |s| s.visible())
}

impl Workspace {
    fn terms(&self, cx: &gpui::App) -> Vec<Term> {
        self.store
            .read(cx)
            .sessions
            .iter()
            .map(|s| Term { id: s.id, title: s.title.clone(), cwd: s.cwd.clone(), project: s.project_id, exit: s.exit_code, running: s.running() })
            .collect()
    }

    /// The second line of a row: `[icon] project · folder`.
    fn where_line(&self, project: Option<i64>, cwd: &str, t: Tok, cx: &gpui::App) -> Div {
        let line = div().flex().items_center().gap_1().text_size(fs(10.5)).text_color(t.faint);
        match project.and_then(|id| self.store.read(cx).project(id)) {
            Some(p) => line
                .child(icon(project_icon(p.icon.as_deref())).size(px(10.)).text_color(project_color(p, t)))
                .child(div().truncate().child(format!("{} · {}", p.name, tilde(cwd)))),
            None => line.child(div().truncate().child(tilde(cwd))),
        }
    }

    fn panel_header(&mut self, panel: SidebarPanel, shown: usize, total: usize, caption: Option<&str>, extra: impl Fn() -> Vec<PopupMenuItem> + 'static, cx: &mut Context<Self>) -> Div {
        let t = *cx.global::<Tok>();
        let index = panel_index(panel);
        let sort = self.sorts[index];
        let this = cx.entity().downgrade();
        let filtering = !self.filter.read(cx).value().is_empty();
        let caption = if filtering { format!("{shown} of {total}") } else { caption.unwrap_or(SORTS[index][sort]).to_string() };
        div()
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .pt_2()
                    .pb_1()
                    .child(div().flex_1().child(Input::new(&self.filter).xsmall().cleanable(true).prefix(icon("search").size(px(14.)).text_color(t.faint))))
                    .child(Button::new("panel-menu").ghost().xsmall().icon(icon("ellipsis")).tooltip("Sort and view").dropdown_menu(move |menu, _, _| {
                        let menu = SORTS[index].iter().enumerate().fold(menu.min_w(px(176.)).label("Sort by"), |menu, (i, label)| {
                            menu.item(
                                item(&this, *label, move |this, _, cx| {
                                    this.sorts[index] = i;
                                    this.refresh(cx);
                                })
                                .checked(i == sort),
                            )
                        });
                        let extra = extra();
                        if extra.is_empty() { menu } else { extra.into_iter().fold(menu.separator(), |menu, item| menu.item(item)) }
                    })),
            )
            .child(div().px_3().pb_1().text_size(fs(10.5)).font_semibold().text_color(t.faint).child(caption.to_uppercase()))
    }

    pub(super) fn sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let panel = self.store.read(cx).settings.sidebar_panel;
        let (header, list) = match panel {
            SidebarPanel::Active => self.active_panel(cx),
            SidebarPanel::Project => self.project_panel(window, cx),
            SidebarPanel::Bookmark | SidebarPanel::History => self.tabs_panel(panel, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().id("panel-list").flex_1().min_h_0().overflow_y_scroll().px(px(6.)).pb_3().children(list))
            .into_any_element()
    }

    // ---- Active -----------------------------------------------------------------------------

    fn active_panel(&mut self, cx: &mut Context<Self>) -> (Div, Vec<AnyElement>) {
        let t = *cx.global::<Tok>();
        let this = cx.entity().downgrade();
        let query = self.filter.read(cx).value().to_lowercase();
        let all = self.terms(cx);
        // One row per group; the tab it would show stands for it.
        struct Row {
            id: i64,
            name: String,
            count: usize,
            running: bool,
            unread: bool,
            on: bool,
            shown: Term,
        }
        let (rows, total) = {
            let store = self.store.read(cx);
            let active = store.active_session().map(|s| s.group_id);
            let rows: Vec<Row> = store
                .groups
                .iter()
                .filter_map(|g| {
                    let ids: Vec<i64> = store.sessions.iter().filter(|s| s.group_id == g.id).map(|s| s.id).collect();
                    let shown = all.iter().find(|s| Some(s.id) == store.group_tab(g.id))?.clone();
                    let name = store.group_name(g.id);
                    let hit = query.is_empty() || name.to_lowercase().contains(&query) || all.iter().any(|s| ids.contains(&s.id) && (s.title.to_lowercase().contains(&query) || s.cwd.to_lowercase().contains(&query)));
                    hit.then(|| Row {
                        id: g.id,
                        name,
                        count: ids.len(),
                        running: all.iter().any(|s| ids.contains(&s.id) && s.running),
                        unread: ids.iter().any(|id| self.unread.contains(id)),
                        on: active == Some(g.id),
                        shown,
                    })
                })
                .collect();
            (rows, store.groups.len())
        };
        let mut shown = rows;
        match self.sorts[0] {
            1 => shown.sort_by_key(|g| g.name.to_lowercase()),
            2 => shown.sort_by_key(|g| (!g.running, g.id)),
            _ => {}
        }
        // Same rule as the project rail: a row can only be dragged while the list is in the
        // order you put it in, and a filtered list is not that list.
        let manual = self.sorts[0] == 0 && query.is_empty();
        let extra = move || {
            vec![
                item(&this, "New group  ⌘N", |this, window, cx| this.new_group(window, cx)),
                item(&this, "New terminal  ⌘T", |this, window, cx| this.open_terminal(this.active_project, None, window, cx)),
            ]
        };
        let header = self.panel_header(SidebarPanel::Active, shown.len(), total, None, extra, cx);

        let mut list: Vec<AnyElement> = Vec::new();
        // Bookmarks whose terminal is closed: one click from being open again, same folder.
        let pinned: Vec<TabEntry> = if query.is_empty() { self.bookmarks.iter().filter(|b| !all.iter().any(|s| s.id == b.id)).cloned().collect() } else { Vec::new() };
        if !pinned.is_empty() {
            list.push(section("Pinned", t).into_any_element());
            for tab in pinned {
                let (id, cwd, title, project) = (tab.id, tab.cwd.clone(), tab.title.clone(), tab.project_id);
                list.push(
                    row(("pinned", id as u64), false, t)
                        .child(icon("star").size_3().text_color(t.pinned))
                        .child(div().flex_1().truncate().text_size(fs(12.)).child(tab.title.clone()))
                        .child(on_hover(row_button(("pinned-open", id as u64), "plus", "Open", t)))
                        .tooltip(tip(tilde(&tab.cwd)))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_terminal_at(project, &cwd, &title, window, cx)))
                        .into_any_element(),
                );
            }
            list.push(div().h(px(1.)).my_2().bg(t.border).into_any_element());
        }
        if shown.is_empty() {
            list.push(empty(if query.is_empty() { "No groups yet." } else { "No matching groups." }, t).into_any_element());
        }
        for g in shown {
            let id = g.id;
            let name = match self.rename_field(RenameTarget::Group(id), cx) {
                Some(field) => field,
                None => div().truncate().text_size(fs(12.)).child(g.name.clone()).into_any_element(),
            };
            let status = if g.unread { t.brand } else if g.running { t.ok } else { status_color(g.shown.exit, t) };
            let dragged = SharedString::from(g.name.clone());
            list.push(
                row(("group", id as u64), g.on, t)
                    // Drag the row to reorder the rail; drop a terminal on it and that
                    // terminal joins this group's strip.
                    .relative()
                    .when(manual, |el| {
                        el.on_drag(DragGroup { id, label: dragged }, |drag, _, _, cx| ghost(&drag.label, cx))
                            .child(drop_line_y::<DragGroup>(t))
                            .on_drop(cx.listener(move |this, drag: &DragGroup, _, cx| {
                                let dropped = drag.id;
                                this.store.update(cx, |store, cx| store.place_group(dropped, Some(id), cx));
                            }))
                    })
                    .drag_over::<DragTab>(move |style, _, _, _| style.bg(t.active).border_1().border_color(t.brand))
                    .on_drop(cx.listener(move |this, drag: &DragTab, _, cx| {
                        let dropped = drag.id;
                        this.store.update(cx, |store, cx| store.place_tab(dropped, id, None, cx));
                    }))
                    .child(dot(status))
                    .child(div().flex_1().min_w_0().child(name).child(self.where_line(g.shown.project, &g.shown.cwd, t, cx)))
                    .when(g.count > 1, |el| el.child(div().flex_none().text_size(fs(10.5)).text_color(t.faint).child(g.count.to_string())))
                    .child(on_hover(row_button(("group-close", id as u64), "x", "Close group", t)).on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_group(id, window, cx);
                    })))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            this.start_rename(RenameTarget::Group(id), window, cx);
                        } else {
                            this.select_group(id, window, cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        (header, list)
    }

    // ---- Project ----------------------------------------------------------------------------

    fn project_panel(&mut self, _: &mut Window, cx: &mut Context<Self>) -> (Div, Vec<AnyElement>) {
        let t = *cx.global::<Tok>();
        let this = cx.entity().downgrade();
        let query = self.filter.read(cx).value().to_lowercase();
        let terms = self.terms(cx);
        let active = self.store.read(cx).active;
        let (all, presets, git) = {
            let store = self.store.read(cx);
            (store.projects.clone(), store.presets.clone(), store.git.clone())
        };
        let ports: Vec<Vec<u16>> = all.iter().map(|p| self.store.read(cx).ports.of(p.id)).collect();
        let count = |id: i64| terms.iter().filter(|s| s.project == Some(id)).count();
        let mut shown: Vec<usize> = (0..all.len())
            .filter(|i| {
                let p = &all[*i];
                query.is_empty() || p.name.to_lowercase().contains(&query) || p.folders.iter().any(|f| f.name.to_lowercase().contains(&query) || f.path.to_lowercase().contains(&query))
            })
            .collect();
        match self.sorts[1] {
            1 => shown.sort_by_key(|i| all[*i].name.to_lowercase()),
            2 => shown.sort_by_key(|i| std::cmp::Reverse(count(all[*i].id))),
            _ => {}
        }
        // Dragging a group is only meaningful while the rail is in the order you put it in:
        // under Name or Terminal count the list re-sorts out from under the drop and the row
        // springs back, which reads as a bug rather than as a rule. Filtering hides the rows
        // in between, so it is off there too.
        let manual = self.sorts[1] == 0 && query.is_empty();
        let extra = Vec::new;
        let header = self.panel_header(SidebarPanel::Project, shown.len(), all.len(), None, extra, cx);

        let mut list: Vec<AnyElement> = Vec::new();
        if all.is_empty() {
            list.push(empty("No projects yet. Add one from the + button above, then add folders to it.", t).into_any_element());
        }
        for index in shown {
            let p = &all[index];
            let id = p.id;
            let mine: Vec<&Term> = terms.iter().filter(|s| s.project == Some(id)).collect();
            let running = mine.iter().filter(|s| s.running).count();
            let my_presets: Vec<(i64, String, usize)> = presets.iter().filter(|x| x.project_id == id).map(|x| (x.id, x.name.clone(), x.steps.len())).collect();
            let folders: Vec<(String, String)> = p.folders.iter().map(|f| (f.name.clone(), f.path.clone())).collect();
            let name = match self.rename_field(RenameTarget::Project(id), cx) {
                Some(field) => field,
                None => div()
                    .id(("project-name", id as u64))
                    .flex_1()
                    .truncate()
                    .text_size(fs(12.5))
                    .font_medium()
                    .child(p.name.clone())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            this.start_rename(RenameTarget::Project(id), window, cx);
                        } else {
                            this.select_project(id, window, cx);
                        }
                    }))
                    .into_any_element(),
            };
            let (menu_this, menu_presets, menu_folders, first_preset) = (this.clone(), my_presets.clone(), folders.clone(), my_presets.first().cloned());
            let dragged = SharedString::from(p.name.clone());
            list.push(
                row(("project", id as u64), self.active_project == Some(id), t)
                    .gap_1()
                    .px_1()
                    // Drag the row to reorder the rail; drop a terminal on it to file that
                    // terminal here. Which of the two is happening is read off the drag's
                    // own type, so neither has to be told apart by hand.
                    .relative()
                    .when(manual, |el| {
                        el.on_drag(DragProject { id, label: dragged }, |drag, _, _, cx| ghost(&drag.label, cx))
                            .child(drop_line_y::<DragProject>(t))
                            .on_drop(cx.listener(move |this, drag: &DragProject, _, cx| {
                                let dropped = drag.id;
                                this.store.update(cx, |store, cx| store.place_project(dropped, Some(id), cx));
                            }))
                    })
                    .drag_over::<DragTab>(move |style, _, _, _| style.bg(t.active).border_1().border_color(t.brand))
                    .on_drop(cx.listener(move |this, drag: &DragTab, _, cx| {
                        let dropped = drag.id;
                        this.store.update(cx, |store, cx| {
                            // Dropped into a folded group the terminal would land out of sight.
                            if store.project(id).is_some_and(|p| p.collapsed) {
                                store.toggle_project(id, cx);
                            }
                            store.move_terminal(dropped, Some(id), cx);
                        });
                    }))
                    .child(
                        div()
                            .id(("project-fold", id as u64))
                            .text_color(t.faint)
                            .child(icon(if p.collapsed { "chevron-right" } else { "chevron-down" }).size(px(13.)))
                            .on_click(cx.listener(move |this, _, _, cx| this.store.update(cx, |store, cx| store.toggle_project(id, cx)))),
                    )
                    .child(self.decor(p, t))
                    .child(name)
                    .when(running > 0, |el| el.child(div().text_size(fs(10.)).text_color(t.ok).child(running.to_string())))
                    .when_some(first_preset, |el, (preset, preset_name, _)| {
                        el.child(on_hover(row_button(("project-run", id as u64), "play", &format!("Run {preset_name}"), t)).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.run_preset(preset, cx);
                        })))
                    })
                    .child(Button::new(("project-menu", id as u64)).ghost().xsmall().icon(icon("ellipsis")).dropdown_menu(move |menu, window, cx| {
                        let this = &menu_this;
                        let menu = menu.min_w(px(208.));
                        let menu = if menu_folders.len() > 1 {
                            let (folders, sub) = (menu_folders.clone(), this.clone());
                            menu.submenu("New terminal", window, cx, move |menu, _, _| {
                                folders
                                    .iter()
                                    .fold(menu, |menu, (name, path)| {
                                        let path = path.clone();
                                        menu.item(item(&sub, name.clone(), move |this, window, cx| this.open_terminal(Some(id), Some(&path), window, cx)))
                                    })
                                    .separator()
                                    .item(item(&sub, "Home", move |this, window, cx| this.open_terminal_at(Some(id), "", "", window, cx)))
                            })
                        } else {
                            menu.item(item(this, "New terminal", move |this, window, cx| this.open_terminal(Some(id), None, window, cx)))
                        };
                        let menu = menu
                            .item(item(this, "Rename", move |this, window, cx| this.start_rename(RenameTarget::Project(id), window, cx)))
                            .separator()
                            .item(item(this, "Add folder…", move |this, window, cx| this.open_for_project(id, window, cx)))
                            .item(item(this, "Add Folder — Finder", move |this, _, cx| this.pick_folder(id, cx)))
                            .item(item(this, "Scan folders…", move |this, window, cx| this.open_import(Some(id), window, cx)));
                        let menu = if menu_presets.is_empty() {
                            menu
                        } else {
                            menu_presets.iter().fold(menu.separator(), |menu, (preset, name, steps)| {
                                let preset = *preset;
                                menu.item(item(this, format!("{name}  ·  {steps} steps"), move |this, _, cx| this.run_preset(preset, cx)).icon(icon("play")))
                            })
                        };
                        let menu = if running > 0 {
                            menu.separator().item(item(this, "Stop all", move |this, _, cx| this.store.update(cx, |store, cx| store.stop_project(id, cx))).icon(icon("square")))
                        } else {
                            menu
                        };
                        menu.separator().item(item(this, "Delete project", move |this, window, cx| this.delete_project(id, window, cx)))
                    }))
                    .into_any_element(),
            );
            if p.collapsed {
                continue;
            }
            let mut inner = div().pl_5();
            for f in &p.folders {
                let (folder, path) = (f.id, f.path.clone());
                let state = git.get(&f.path).and_then(|g| g.branch.as_ref().map(|b| format!(" · {b}{}", if g.dirty { "*" } else { "" }))).unwrap_or_default();
                inner = inner.child(
                    row(("folder", folder as u64), false, t)
                        .py(px(2.))
                        .text_size(fs(11.5))
                        .text_color(t.muted)
                        .child(icon("git-branch").size(px(11.)))
                        .child(div().flex_1().truncate().child(format!("{}{state}", f.name)))
                        .child(on_hover(row_button(("folder-remove", folder as u64), "x", "Remove", t)).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.store.update(cx, |store, cx| store.remove_folder(folder, cx));
                        })))
                        .tooltip(tip(format!("New terminal in {}", tilde(&f.path))))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_terminal(Some(id), Some(&path), window, cx))),
                );
            }
            for s in mine {
                inner = inner.child(self.tree_terminal(s, active == Some(s.id), t, cx));
            }
            if !ports[index].is_empty() {
                inner = inner.child(div().flex().flex_wrap().gap_1().px(px(6.)).py_1().text_color(t.muted).children(ports[index].iter().map(|port| port_chip(*port, t))));
            }
            list.push(inner.into_any_element());
        }
        let loose: Vec<&Term> = terms
            .iter()
            .filter(|s| s.project.is_none() && (query.is_empty() || s.title.to_lowercase().contains(&query) || s.cwd.to_lowercase().contains(&query)))
            .collect();
        // The terminals under no project at all, as a group like any other: it folds, it can
        // be made current, and a terminal dropped on it leaves whichever project it was in.
        // Always drawn, even empty — an empty one is exactly when you need somewhere to drop.
        let (collapsed, on) = {
            let store = self.store.read(cx);
            (store.settings.loose_collapsed, store.active_session().is_some_and(|s| s.project_id.is_none()))
        };
        let running = loose.iter().filter(|s| s.running).count();
        list.push(
            row("loose", on, t)
                .gap_1()
                .px_1()
                .mt_1()
                .child(
                    div()
                        .id("loose-fold")
                        .text_color(t.faint)
                        .child(icon(if collapsed { "chevron-right" } else { "chevron-down" }).size(px(13.)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.store.update(cx, |store, cx| store.update_settings(cx, |s| s.loose_collapsed = !s.loose_collapsed));
                        })),
                )
                .child(icon(project_icon(None)).size(px(13.)).text_color(t.faint))
                .child(div().flex_1().truncate().text_size(fs(12.5)).font_medium().text_color(t.muted).child("No project"))
                .when(running > 0, |el| el.child(div().text_size(fs(10.)).text_color(t.ok).child(running.to_string())))
                .drag_over::<DragTab>(move |style, _, _, _| style.bg(t.active).border_1().border_color(t.brand))
                .on_drop(cx.listener(move |this, drag: &DragTab, _, cx| {
                    let dropped = drag.id;
                    this.store.update(cx, |store, cx| {
                        store.update_settings(cx, |s| s.loose_collapsed = false);
                        store.move_terminal(dropped, None, cx);
                    });
                }))
                .tooltip(tip("Terminals that belong to no group"))
                .on_click(cx.listener(move |this, _, window, cx| this.select_loose(window, cx)))
                .into_any_element(),
        );
        if !collapsed {
            let mut inner = div().pl_5();
            for s in loose {
                inner = inner.child(self.tree_terminal(s, active == Some(s.id), t, cx));
            }
            list.push(inner.into_any_element());
        }
        (header, list)
    }

    /// A terminal as a leaf under its project.
    fn tree_terminal(&self, s: &Term, on: bool, t: Tok, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = s.id;
        let title = match self.rename_field(RenameTarget::Terminal(id), cx) {
            Some(field) => field,
            None => div().flex_1().truncate().child(s.title.clone()).into_any_element(),
        };
        let dragged = SharedString::from(s.title.clone());
        row(("leaf", id as u64), on, t)
            .on_drag(DragTab { id, label: dragged }, |drag, _, _, cx| ghost(&drag.label, cx))
            .py(px(2.))
            .text_size(fs(11.5))
            .text_color(if on { t.text } else { t.muted })
            .child(dot(status_color(s.exit, t)))
            .child(title)
            .child(on_hover(row_button(("leaf-close", id as u64), "x", "Close", t)).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.close(id, cx);
            })))
            .tooltip(tip(format!("{} — double-click to rename", tilde(&s.cwd))))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 {
                    this.start_rename(RenameTarget::Terminal(id), window, cx);
                } else {
                    this.select(id, window, cx);
                }
            }))
    }

    /// The project's mark, which opens the colour and icon picker. A click saves at once.
    fn decor(&self, project: &crate::projects::Project, t: Tok) -> impl IntoElement + use<> {
        let (id, color, glyph) = (project.id, project.color.clone(), project.icon.clone());
        let store = self.store.clone();
        Popover::new(("decor", id as u64)).trigger(Button::new(("decor-trigger", id as u64)).ghost().xsmall().compact().child(project_mark(project, t))).content(move |_, _, cx| {
            let t = *cx.global::<Tok>();
            let look = {
                let (store, color, glyph) = (store.clone(), color.clone(), glyph.clone());
                move |new_color: Option<Option<String>>, new_icon: Option<String>, cx: &mut gpui::App| {
                    let color = new_color.unwrap_or(color.clone());
                    let glyph = new_icon.or(glyph.clone());
                    store.update(cx, |store, cx| store.set_project_look(id, color.as_deref(), glyph.as_deref(), cx));
                }
            };
            let swatch = |id: SharedString, fill: Option<Hsla>, on: bool| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size_6()
                    .rounded_full()
                    .map(|el| match fill {
                        Some(fill) => el.bg(fill).text_color(gpui::white()),
                        None => el.border_1().border_color(t.border).text_color(t.muted),
                    })
                    .when(on, |el| el.child(icon("check").size_3()))
            };
            let none = {
                let look = look.clone();
                swatch("no-color".into(), None, color.is_none()).tooltip(tip("No color")).on_click(move |_, _, cx| look(Some(None), None, cx))
            };
            let colors = PROJECT_COLORS.iter().map(|hex| {
                let look = look.clone();
                swatch(SharedString::from(*hex), theme::parse_hex(hex), color.as_deref() == Some(*hex)).on_click(move |_, _, cx| look(Some(Some(hex.to_string())), None, cx))
            });
            let current = project_icon(glyph.as_deref());
            let icons = PROJECT_ICONS.iter().map(|key| {
                let look = look.clone();
                let name = project_icon(Some(key));
                div()
                    .id(SharedString::from(*key))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size_8()
                    .rounded_md()
                    .text_color(t.muted)
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .when(name == current, |el| el.bg(t.active).text_color(t.text))
                    .child(icon(name).size_4())
                    .on_click(move |_, _, cx| look(None, Some(key.to_string()), cx))
            });
            div().w(px(268.)).child(div().flex().flex_wrap().gap_1().child(none).children(colors)).child(div().mt_3().flex().flex_wrap().children(icons))
        })
    }

    /// The system folder picker, straight into a project.
    fn pick_folder(&mut self, project: i64, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: true, prompt: Some("Add".into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let paths: Vec<String> = paths.into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
                let _ = this.update(cx, |this, cx| this.store.update(cx, |store, cx| store.add_folders(Some(project), "", &paths, cx)));
            }
        })
        .detach();
    }

    // ---- Bookmark / History -------------------------------------------------------------------

    fn tabs_panel(&mut self, panel: SidebarPanel, cx: &mut Context<Self>) -> (Div, Vec<AnyElement>) {
        let t = *cx.global::<Tok>();
        let bookmark = panel == SidebarPanel::Bookmark;
        let tabs = self.tabs.clone();
        let filtering = !self.filter.read(cx).value().is_empty();
        let header = self.panel_header(panel, tabs.len(), tabs.len(), Some(if bookmark { "Saved" } else { "Previously opened tabs" }), Vec::new, cx);
        let now = now_ms();
        let mut list: Vec<AnyElement> = Vec::new();
        if tabs.is_empty() {
            let text = match (bookmark, filtering) {
                (_, true) => "Nothing matches.",
                (true, _) => "No bookmarks yet. Star a terminal from the title bar.",
                (false, _) => "No tabs recorded yet.",
            };
            list.push(empty(text, t).into_any_element());
        }
        for tab in tabs {
            let (id, cwd, title, project) = (tab.id, tab.cwd.clone(), tab.title.clone(), tab.project_id);
            list.push(
                row(("tab-entry", id as u64), false, t)
                    .child(dot(if tab.closed_at.is_none() { t.ok } else { t.faint }))
                    .child(div().flex_1().min_w_0().child(div().truncate().text_size(fs(12.)).child(tab.title.clone())).child(self.where_line(tab.project_id, &tab.cwd, t, cx)))
                    .child(div().flex_none().text_size(fs(10.)).text_color(t.faint).child(ago(tab.closed_at.unwrap_or(tab.opened_at), now)))
                    .child(
                        row_button(("tab-star", id as u64), "star", if tab.bookmarked { "Remove bookmark" } else { "Add bookmark" }, t)
                            .when(tab.bookmarked, |el| el.text_color(t.pinned))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_bookmark(id, cx);
                            })),
                    )
                    .child(on_hover(row_button(("tab-forget", id as u64), "trash", "Remove from history", t)).on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.forget_tab(id, cx);
                    })))
                    // Always a new terminal in that folder: the old PTY died with its tab.
                    .on_click(cx.listener(move |this, _, window, cx| this.open_terminal_at(project, &cwd, &title, window, cx)))
                    .into_any_element(),
            );
        }
        (header, list)
    }

    // ---- right panel --------------------------------------------------------------------------

    pub(super) fn inspector(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.global::<Tok>();
        let store = self.store.read(cx);
        let tab = store.settings.inspector_tab;
        let strip = div().flex().flex_none().gap_1().px_2().pt_3().pb_2().children([(InspectorTab::Info, "Info", "info"), (InspectorTab::Command, "Command", "terminal"), (InspectorTab::Preset, "Preset", "list-ordered")].map(
            |(value, label, glyph)| {
                div()
                    .id(label)
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_1p5()
                    .py_1()
                    .rounded_md()
                    .text_size(fs(12.))
                    .map(|el| if value == tab { el.bg(t.active).text_color(t.text) } else { el.text_color(t.muted).hover(|s| s.bg(t.hover)) })
                    .child(icon(glyph).size(px(14.)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_inspector_tab(value, cx)))
            },
        ));
        let mut body = div().id("inspector-body").flex_1().min_h_0().overflow_y_scroll().px_3().pb_3().text_size(fs(12.));
        let Some(session) = store.active_session() else {
            return div().size_full().flex().flex_col().child(strip).child(body.child(empty("No active terminal.", t))).into_any_element();
        };
        let id = session.id;
        let line = |key: &str, value: AnyElement| div().flex().items_center().justify_between().gap_3().py_1p5().child(div().flex_none().text_color(t.muted).child(key.to_string())).child(value);
        let text = |value: String| div().truncate().font_medium().child(value).into_any_element();
        match tab {
            InspectorTab::Info => {
                let project = session.project_id.and_then(|p| store.project(p));
                let ports = project.map(|p| store.ports.of(p.id)).unwrap_or_default();
                body = body
                    .child(line("Title", text(session.title.clone())))
                    .child(line("Project", text(project.map(|p| p.name.clone()).unwrap_or_else(|| "no project".into()))))
                    .child(line("Folder", text(tilde(&session.cwd))))
                    .child(line("Shell", text(session.shell.clone())))
                    .child(line(
                        "Status",
                        match (session.running(), session.exit_code) {
                            (true, _) => div().text_color(t.ok).font_medium().child(format!("running · pid {}", session.pid.unwrap_or(0))).into_any_element(),
                            (false, code) => div().text_color(t.danger).font_medium().child(format!("exited {}", code.map(|c| c.to_string()).unwrap_or_else(|| "—".into()))).into_any_element(),
                        },
                    ))
                    .when(!ports.is_empty(), |el| el.child(line("Ports", div().flex().gap_1().text_color(t.muted).children(ports.iter().map(|p| port_chip(*p, t))).into_any_element())))
                    .when(!session.running(), |el| {
                        el.child(div().mt_3().child(Button::new("inspector-restart").primary().small().w_full().icon(icon("play")).label("Restart terminal").on_click(cx.listener(
                            move |this, _, window, cx| this.restart(id, window, cx),
                        ))))
                    });
            }
            InspectorTab::Command => {
                if self.commands.is_empty() {
                    body = body.child(empty("No commands recorded in this folder yet.", t));
                }
                let mono = cx.global::<gpui_kit::component::Theme>().mono_font_family.clone();
                body = body.children(self.commands.iter().map(|c| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(div().flex_1().truncate().font_family(mono.clone()).text_size(fs(11.)).child(c.text.replace('\n', " ⏎ ")))
                        .child(div().flex_none().text_size(fs(10.)).text_color(t.faint).child(format!("{}×", c.run_count)))
                }));
            }
            InspectorTab::Preset => {
                let presets: Vec<(i64, String, usize)> =
                    store.presets.iter().filter(|p| Some(p.project_id) == session.project_id).map(|p| (p.id, p.name.clone(), p.steps.len())).collect();
                if presets.is_empty() {
                    body = body.child(empty("This project has no presets yet.", t));
                }
                body = body.children(presets.into_iter().map(|(preset, name, steps)| {
                    row(("preset", preset as u64), false, t)
                        .child(icon("play").size(px(14.)).text_color(t.muted))
                        .child(div().flex_1().truncate().child(name))
                        .child(div().text_size(fs(10.)).text_color(t.faint).child(format!("{steps} steps")))
                        .on_click(cx.listener(move |this, _, _, cx| this.run_preset(preset, cx)))
                }));
            }
        }
        div().size_full().flex().flex_col().child(strip).child(body).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::ago;

    #[test]
    fn ago_picks_the_largest_unit() {
        let now = 10 * 86_400_000;
        assert_eq!(ago(now - 20_000, now), "just now");
        assert_eq!(ago(now - 5 * 60_000, now), "5m");
        assert_eq!(ago(now - 3 * 3_600_000, now), "3h");
        assert_eq!(ago(now - 2 * 86_400_000, now), "2d");
        // A clock that moved backwards is not a negative age.
        assert_eq!(ago(now + 60_000, now), "just now");
    }
}
