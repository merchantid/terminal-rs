//! The Open page: walk to a folder by typing or by columns, open a terminal there.
//!
//! The path field is the only state that matters. Everything else — which columns exist,
//! what the last one is filtered by — is derived from its text on every render, so the
//! keyboard and the mouse cannot disagree about where you are.

use crate::paths::{basename, home, tilde};
use crate::projects::{self, DirEntry};
use crate::store::Store;
use crate::ui::theme::{Tok, fs, icon};
use crate::ui::workspace::{item, project_mark, row_button, tip};
use gpui::AppContext as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    ClickEvent, ClipboardItem, Context, Div, Entity, EventEmitter, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, ScrollHandle, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _};
use std::collections::HashMap;

pub enum OpenEvent {
    Close,
    Terminal { cwd: String, project: Option<i64> },
}

pub struct OpenPage {
    store: Entity<Store>,
    field: Entity<InputState>,
    /// The project new folders get filed under, if any.
    target: Option<i64>,
    cursor: usize,
    /// Listings by path. Dropped whenever the page is shown again, so it is never staler
    /// than one visit.
    cache: HashMap<String, Vec<DirEntry>>,
    new_folder: Option<(String, Entity<InputState>, Subscription)>,
    recent: Vec<String>,
    last_dir: String,
    strip: ScrollHandle,
    last_column: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenEvent> for OpenPage {}

/// Splits what was typed into the folder being shown and the fragment filtering it.
/// `~/pro` → (`/Users/x`, `pro`); `~/project/` → (`/Users/x/project`, ``).
pub fn split_path(typed: &str, home: &str) -> (String, String) {
    // A path pasted after what was already there starts over, the way a shell reads it:
    // `~/project//tmp/x` is `/tmp/x`, and `~/a/~/b` is `~/b`.
    let typed = typed.rfind("//").map(|at| &typed[at + 1..]).unwrap_or(typed);
    let typed = typed.rfind("/~/").map(|at| &typed[at + 1..]).unwrap_or(typed);
    let full = match typed.strip_prefix('~') {
        Some(rest) => format!("{home}{rest}"),
        None => typed.to_string(),
    };
    match full.rfind('/') {
        None => (home.to_string(), full),
        Some(0) => ("/".to_string(), full[1..].to_string()),
        Some(at) => (full[..at].to_string(), full[at + 1..].to_string()),
    }
}

/// Every folder from the root column down to `dir`. The root is home when `dir` is inside
/// it — nobody wants to click through `/Users/x` each time.
pub fn column_paths(dir: &str, home: &str) -> Vec<String> {
    let root = if dir == home || dir.starts_with(&format!("{home}/")) { home } else { "/" };
    let mut out = vec![root.to_string()];
    let rest = dir[root.len().min(dir.len())..].trim_matches('/');
    for part in rest.split('/').filter(|p| !p.is_empty()) {
        let parent = out.last().unwrap().trim_end_matches('/');
        out.push(format!("{parent}/{part}"));
    }
    out
}

/// How well a folder name answers what was typed. `None` when it does not answer it at all.
///
/// Ported from orbit-lite's `src/shared/fuzzy.ts`: typing is a search, not a prefix, so
/// `tah` has to reach `marketplace-theme` as well as `el-tahfizh` — and the letters it
/// matched come back with it, because a ranking nobody can see reads as random order.
fn rank(name: &str, needle: &str) -> Option<Match> {
    let wanted: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if wanted.is_empty() {
        return Some(Match { tier: 0, score: 0, hits: Vec::new() });
    }
    // Byte offset kept alongside the folded char: highlights are byte ranges into the
    // original name, and folding can change how long a character is.
    let chars: Vec<(usize, char)> = name.char_indices().map(|(at, c)| (at, c.to_lowercase().next().unwrap_or(c))).collect();

    if chars.len() >= wanted.len() && chars.iter().zip(&wanted).all(|((_, c), w)| c == w) {
        // Shorter names win among prefix matches: `plan` before `plan-settings`.
        return Some(Match { tier: 0, score: 1000 - name.len() as i64, hits: chars[..wanted.len()].iter().map(|(at, _)| *at).collect() });
    }

    let mut hits = Vec::new();
    let mut score = 0i64;
    let mut last = usize::MAX;
    let mut next = 0;
    for (index, (at, c)) in chars.iter().enumerate() {
        if next == wanted.len() || *c != wanted[next] {
            continue;
        }
        if last.wrapping_add(1) == index {
            // Consecutive matches read as a real substring, not a scatter.
            score += 4;
        } else if index == 0 || matches!(chars[index - 1].1, ' ' | '-' | '_' | '/' | '.') {
            // Starting a word is a strong signal — but only when it starts a run, or
            // `p-l-a-n` would outscore `plan`.
            score += 3;
        }
        score += 1;
        hits.push(*at);
        last = index;
        next += 1;
    }
    (next == wanted.len()).then(|| Match { tier: 1, score: score * 100 - name.len() as i64, hits })
}

struct Match {
    /// Prefix matches before scattered ones.
    tier: u8,
    score: i64,
    /// Byte offsets of the matched characters, for the highlight.
    hits: Vec<usize>,
}

impl OpenPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| InputState::new(window, cx).placeholder("Type or paste a path — / or ~ — or pick a folder on the left"));
        let subscriptions = vec![
            cx.subscribe(&field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.cursor = 0;
                    this.dir_changed(cx);
                }
            }),
            cx.observe(&store, |_, _, cx| cx.notify()),
        ];
        Self {
            store,
            field,
            target: None,
            cursor: 0,
            cache: HashMap::new(),
            new_folder: None,
            recent: Vec::new(),
            last_dir: String::new(),
            strip: ScrollHandle::new(),
            last_column: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Called when the page comes on screen.
    pub fn shown(&mut self, target: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        self.cache.clear();
        if target.is_some() {
            self.target = target;
        }
        if self.target.is_some_and(|id| self.store.read(cx).project(id).is_none()) {
            self.target = None;
        }
        let store = self.store.read(cx);
        let mut recent: Vec<String> = Vec::new();
        for tab in projects::list_tabs(&store.conn, false, "", false).into_iter().take(40) {
            if recent.len() < 6 && !recent.contains(&tab.cwd) {
                recent.push(tab.cwd);
            }
        }
        self.recent = recent;
        if self.field.read(cx).value().is_empty() {
            let start = Some(store.settings.browse_path.clone()).filter(|p| std::path::Path::new(p).is_dir()).unwrap_or_else(home_string);
            self.go(&start, window, cx);
        }
        self.field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    fn dir(&self, cx: &gpui::App) -> (String, String) {
        split_path(&self.field.read(cx).value(), &home_string())
    }

    fn go(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = if path == "/" { "/".to_string() } else { format!("{}/", tilde(path)) };
        self.field.update(cx, |field, cx| {
            field.set_value(text, window, cx);
            field.focus(window, cx);
        });
        self.cursor = 0;
        self.dir_changed(cx);
    }

    fn dir_changed(&mut self, cx: &mut Context<Self>) {
        let (dir, _) = self.dir(cx);
        if dir != self.last_dir {
            self.last_dir = dir.clone();
            self.store.update(cx, |store, cx| store.update_settings(cx, |s| s.browse_path = dir));
            let columns = column_paths(&self.last_dir, &home_string()).len();
            self.strip.scroll_to_item(columns.saturating_sub(1));
        }
        cx.notify();
    }

    fn entries(&mut self, path: &str) -> &Vec<DirEntry> {
        self.cache.entry(path.to_string()).or_insert_with(|| projects::list_dir(path))
    }

    /// What the last column shows: the folder's children, ranked by what was typed, each
    /// with the byte offsets that matched.
    fn visible(&mut self, cx: &gpui::App) -> Vec<(DirEntry, Vec<usize>)> {
        let (dir, needle) = self.dir(cx);
        let mut ranked: Vec<(DirEntry, Match)> = self.entries(&dir).iter().filter_map(|e| rank(&e.name, &needle).map(|m| (e.clone(), m))).collect();
        // Stable: with nothing typed every score ties, so the listing keeps its own order.
        ranked.sort_by(|a, b| a.1.tier.cmp(&b.1.tier).then(b.1.score.cmp(&a.1.score)));
        ranked.into_iter().map(|(entry, m)| (entry, m.hits)).collect()
    }

    fn terminal_at(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(target) = self.target {
            let filed = self.store.read(cx).project(target).is_some_and(|p| p.folders.iter().any(|f| f.path == path));
            if !filed {
                self.store.update(cx, |store, cx| store.add_folders(Some(target), "", &[path.to_string()], cx));
            }
        }
        cx.emit(OpenEvent::Terminal { cwd: path.to_string(), project: self.target });
    }

    fn keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.new_folder.is_some() {
            if event.keystroke.key == "escape" {
                self.new_folder = None;
                self.field.update(cx, |field, cx| field.focus(window, cx));
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let shown = self.visible(cx);
        let (dir, needle) = self.dir(cx);
        let under = shown.get(self.cursor).map(|(entry, _)| entry.path.clone());
        let m = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "down" => self.cursor = (self.cursor + 1).min(shown.len().saturating_sub(1)),
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "enter" if m.platform || m.control => self.terminal_at(&under.unwrap_or(dir), cx),
            "right" | "tab" | "enter" => match under {
                Some(path) => self.go(&path, window, cx),
                None => return,
            },
            // shortcut: Left always walks up when nothing is typed after the last slash; it
            // does not move the caret inside the path. Edit with the mouse or Backspace.
            "left" | "backspace" if needle.is_empty() => {
                let top = column_paths(&dir, &home_string()).remove(0);
                if dir == top {
                    return cx.stop_propagation();
                }
                let parent = std::path::Path::new(&dir).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
                self.go(&parent, window, cx);
            }
            "escape" => cx.emit(OpenEvent::Close),
            _ => return,
        }
        self.last_column.scroll_to_item(self.cursor);
        cx.stop_propagation();
        cx.notify();
    }

    fn start_folder(&mut self, column: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Folder name"));
        input.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => {
                let Some((parent, _, _)) = this.new_folder.take() else { return };
                let name = input.read(cx).value().to_string();
                if !name.trim().is_empty() {
                    match projects::make_dir(&parent, &name) {
                        Ok(made) => {
                            this.cache.remove(&parent);
                            this.go(&made.path, window, cx);
                        }
                        Err(error) => window.push_notification(Notification::error(error.to_string()), cx),
                    }
                }
                cx.notify();
            }
            InputEvent::Blur => {
                this.new_folder = None;
                cx.notify();
            }
            _ => {}
        });
        self.new_folder = Some((column, input, subscription));
        cx.notify();
    }

    fn rail(&self, dir: &str, t: Tok, cx: &mut Context<Self>) -> Stateful<Div> {
        let store = self.store.read(cx);
        let mut filed: Vec<String> = store.projects.iter().flat_map(|p| p.folders.iter().map(|f| f.path.clone())).collect();
        filed.sort();
        filed.dedup();
        let h = home_string();
        let places: Vec<String> = ["", "/Documents", "/Desktop", "/Downloads"].iter().map(|p| format!("{h}{p}")).collect();
        let mut rail = div().id("open-rail").w(px(208.)).flex_none().h_full().py_3().bg(t.sunken).border_r_1().border_color(t.border).overflow_y_scroll().child(
            div().px_4().pb_1().text_size(fs(13.)).font_semibold().child("Open by path"),
        );
        for (title, glyph, paths) in [("Recent folders", "clock", &self.recent), ("In the sidebar", "folder", &filed), ("Places", "folder", &places)] {
            if paths.is_empty() {
                continue;
            }
            rail = rail.child(div().px_4().pt_3().pb_1().text_size(fs(10.)).font_semibold().text_color(t.faint).child(title.to_uppercase()));
            for path in paths {
                let go = path.clone();
                let label = if *path == h { "Home".to_string() } else { basename(path).to_string() };
                rail = rail.child(
                    div()
                        .id(gpui::SharedString::from(format!("{title}:{path}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .mx_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_size(fs(12.5))
                        .map(|el| if path == dir { el.bg(t.active) } else { el.hover(|s| s.bg(t.hover)) })
                        .child(icon(glyph).size(px(13.)).text_color(t.faint))
                        .child(div().truncate().child(label))
                        .tooltip(tip(tilde(path)))
                        .on_click(cx.listener(move |this, _, window, cx| this.go(&go, window, cx))),
                );
            }
        }
        rail
    }

    fn column(&mut self, path: &str, next: Option<&str>, last: bool, t: Tok, cx: &mut Context<Self>) -> Stateful<Div> {
        let h = home_string();
        let width = self.store.read(cx).settings.browse_column_width.clamp(150., 460.);
        let name = if path == h { "~".to_string() } else if path == "/" { "/".to_string() } else { basename(path).to_string() };
        let entries: Vec<(DirEntry, Vec<usize>)> = if last { self.visible(cx) } else { self.entries(path).iter().cloned().map(|e| (e, Vec::new())).collect() };
        let (target, filed): (Option<(i64, String, Vec<String>)>, Vec<String>) = {
            let store = self.store.read(cx);
            (
                self.target.and_then(|id| store.project(id)).map(|p| (p.id, p.name.clone(), p.folders.iter().map(|f| f.path.clone()).collect())),
                store.projects.iter().flat_map(|p| p.folders.iter().map(|f| f.path.clone())).collect(),
            )
        };
        let (for_folder, for_copy, for_terminal) = (path.to_string(), path.to_string(), path.to_string());
        let hover = |button: Stateful<Div>| button.invisible().group_hover("column", |s| s.visible());
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(t.border)
            .child(div().flex_1().truncate().text_size(fs(10.5)).font_semibold().text_color(t.faint).child(name.to_uppercase()))
            .when(!entries.is_empty(), |el| el.child(div().text_size(fs(10.)).text_color(t.faint).child(entries.len().to_string())))
            .child(hover(row_button("new-folder", "folder-plus", &format!("New folder in {name}"), t)).on_click(cx.listener(move |this, _, window, cx| this.start_folder(for_folder.clone(), window, cx))))
            .child(hover(row_button("copy-path", "copy", &format!("Copy path to {name}"), t)).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(for_copy.clone()))))
            .child(hover(row_button("open-here", "square-terminal", &format!("Open Terminal in {name}"), t)).on_click(cx.listener(move |this, _, _, cx| this.terminal_at(&for_terminal, cx))));

        let mut list = div().id("entries").flex_1().min_h_0().overflow_y_scroll().py_1().when(last, |el| el.track_scroll(&self.last_column));
        if let Some((_, input, _)) = self.new_folder.as_ref().filter(|(column, _, _)| column == path) {
            list = list.child(div().flex().items_center().gap_2().px_3().py_1().child(icon("folder-plus").size(px(13.)).text_color(t.brand)).child(div().flex_1().child(Input::new(input).xsmall())));
        }
        if entries.is_empty() {
            list = list.child(div().px_3().py_2().text_size(fs(12.)).text_color(t.faint).child("Nothing here"));
        }
        for (index, (entry, hits)) in entries.into_iter().enumerate() {
            let (go, open, add) = (entry.path.clone(), entry.path.clone(), entry.path.clone());
            let on_path = next == Some(entry.path.as_str());
            let under = last && index == self.cursor;
            let addable = target.as_ref().filter(|(_, _, folders)| !folders.contains(&entry.path)).map(|(id, name, _)| (*id, name.clone()));
            list = list.child(
                div()
                    .id(gpui::SharedString::from(entry.path.clone()))
                    .group("entry")
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py(px(3.))
                    .text_size(fs(12.5))
                    .map(|el| if under { el.bg(t.active) } else if on_path { el.bg(t.hover) } else { el.hover(|s| s.bg(t.hover)) })
                    .child(if entry.is_git { icon("folder-git-2").size(px(14.)).text_color(t.brand) } else { icon("folder").size(px(14.)).text_color(t.faint) })
                    .child(div().flex_1().truncate().child(lit(&entry.name, &hits, t)))
                    .when(filed.contains(&entry.path), |el| el.child(div().text_size(fs(10.)).text_color(t.faint).child("filed")))
                    .when_some(addable, |el, (project, name)| {
                        el.child(row_button("add-to-project", "folder-plus", &format!("Add to {name}"), t).invisible().group_hover("entry", |s| s.visible()).on_click(cx.listener(
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.store.update(cx, |store, cx| store.add_folders(Some(project), "", &[add.clone()], cx));
                            },
                        )))
                    })
                    .child(icon("chevron-right").size_3().text_color(t.faint))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            this.terminal_at(&open, cx);
                        } else {
                            this.go(&go, window, cx);
                        }
                    })),
            );
        }
        div().id(gpui::SharedString::from(format!("column:{path}"))).group("column").flex().flex_col().flex_none().w(px(width)).h_full().border_r_1().border_color(t.border).child(head).child(list)
    }
}

/// The folder name with the matched letters lit, so the ranking is legible rather than magic.
fn lit(name: &str, hits: &[usize], t: Tok) -> gpui::AnyElement {
    if hits.is_empty() {
        return name.to_string().into_any_element();
    }
    let style = HighlightStyle { color: Some(t.brand), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let highlights: Vec<_> = hits.iter().map(|at| (*at..at + name[*at..].chars().next().map_or(1, char::len_utf8), style)).collect();
    StyledText::new(name.to_string()).with_highlights(highlights).into_any_element()
}

fn home_string() -> String {
    home().to_string_lossy().into_owned()
}

impl Render for OpenPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let mono = cx.theme().mono_font_family.clone();
        let (dir, _) = self.dir(cx);
        let paths = column_paths(&dir, &home_string());
        let folder = if dir == home_string() { "~".to_string() } else { basename(&dir).to_string() };
        let (target, projects): (Option<crate::projects::Project>, Vec<(i64, String)>) = {
            let store = self.store.read(cx);
            (self.target.and_then(|id| store.project(id)).cloned(), store.projects.iter().map(|p| (p.id, p.name.clone())).collect())
        };
        let this = cx.entity().downgrade();
        let (chosen, new_name, open_dir) = (self.target, folder.clone(), dir.clone());
        let title = match &target {
            Some(p) => format!("Open Terminal in {folder} under {}", p.name),
            None => format!("Open Terminal in {folder}"),
        };
        let columns: Vec<Stateful<Div>> =
            (0..paths.len()).map(|i| self.column(&paths[i].clone(), paths.get(i + 1).map(String::as_str), i + 1 == paths.len(), t, cx)).collect();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(t.border)
            .child(div().flex_1().font_family(mono.clone()).child(Input::new(&self.field).small()))
            .child(
                Button::new("target")
                    .small()
                    .outline()
                    .map(|button| match &target {
                        Some(p) => button.child(project_mark(p, t)).label(format!("Add to {}", p.name)),
                        None => button.label("Add to… (pick a project)"),
                    })
                    .icon(icon("chevrons-up-down"))
                    .dropdown_menu(move |menu, _, _| {
                        let menu = projects.iter().fold(menu.min_w(px(240.)), |menu, (id, name)| {
                            let id = *id;
                            menu.item(
                                item(&this, name.clone(), move |this: &mut OpenPage, _, cx| {
                                    this.target = if this.target == Some(id) { None } else { Some(id) };
                                    cx.notify();
                                })
                                .checked(chosen == Some(id)),
                            )
                        });
                        let name = new_name.clone();
                        menu.separator().item(
                            item(&this, format!("Create “{name}”"), move |this: &mut OpenPage, _, cx| {
                                this.target = this.store.update(cx, |store, cx| store.create_project(&name, cx));
                                cx.notify();
                            })
                            .icon(icon("plus")),
                        )
                    }),
            )
            .child(
                Button::new("open-terminal")
                    .small()
                    .primary()
                    .icon(icon("square-terminal"))
                    .label("Open Terminal")
                    .tooltip(title)
                    .on_click(cx.listener(move |this, _, _, cx| this.terminal_at(&open_dir, cx))),
            )
            .child(row_button("close-open", "x", "Back to terminal", t).size_8().on_click(cx.listener(|_, _, _, cx| cx.emit(OpenEvent::Close))));

        div()
            .size_full()
            .flex()
            .bg(t.bg)
            .capture_key_down(cx.listener(Self::keys))
            .child(self.rail(&dir, t, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(header)
                    .child(div().id("columns").flex().flex_1().min_h_0().overflow_x_scroll().track_scroll(&self.strip).children(columns))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_1p5()
                            .border_t_1()
                            .border_color(t.border)
                            .text_size(fs(11.))
                            .text_color(t.faint)
                            .child(div().font_family(mono).child(tilde(&dir)))
                            .child("⏎ enter folder · ⌘⏎ open terminal · ⇥ complete · ← → move"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{column_paths, rank, split_path};

    fn score(name: &str, needle: &str) -> Option<(u8, i64)> {
        rank(name, needle).map(|m| (m.tier, m.score))
    }

    #[test]
    fn typing_searches_rather_than_prefixes() {
        // Scattered letters still reach a folder — this is what `contains` used to miss.
        assert!(rank("marketplace-theme", "tah").is_some());
        assert_eq!(rank("el-tahfizh", "tah").unwrap().hits, [3, 4, 5]);
        assert!(rank("el-tahfizh", "zht").is_none(), "out of order is not a match");
        assert!(rank("el-tahfizh", "TAH").is_some(), "case folded");
        // Nothing typed matches everything, with nothing lit.
        assert_eq!(rank("anything", "").unwrap().hits, [] as [usize; 0]);
    }

    #[test]
    fn better_answers_rank_first() {
        // Prefix beats scattered, whatever the scores.
        assert!(score("tahfizh", "tah").unwrap().0 < score("marketplace-theme", "tah").unwrap().0);
        // Among prefix matches the shorter name wins.
        assert!(score("plan", "pla").unwrap().1 > score("plan-settings", "pla").unwrap().1);
        // Among scattered ones a contiguous run beats a scatter.
        assert!(score("el-tahfizh-x", "tah").unwrap().1 > score("t-a-h-x", "tah").unwrap().1);
    }

    #[test]
    fn typed_text_splits_into_folder_and_filter() {
        let h = "/Users/x";
        assert_eq!(split_path("~/pro", h), ("/Users/x".into(), "pro".into()));
        assert_eq!(split_path("~/project/", h), ("/Users/x/project".into(), "".into()));
        assert_eq!(split_path("/et", h), ("/".into(), "et".into()));
        assert_eq!(split_path("/", h), ("/".into(), "".into()));
        assert_eq!(split_path("abc", h), ("/Users/x".into(), "abc".into()));
        assert_eq!(split_path("~", h), ("/Users".into(), "x".into()));
        assert_eq!(split_path("~//tmp/proj/", h), ("/tmp/proj".into(), "".into()));
        assert_eq!(split_path("/etc/~/pro", h), ("/Users/x".into(), "pro".into()));
    }

    #[test]
    fn columns_start_at_home_only_inside_it() {
        let h = "/Users/x";
        assert_eq!(column_paths("/Users/x", h), ["/Users/x"]);
        assert_eq!(column_paths("/Users/x/a/b", h), ["/Users/x", "/Users/x/a", "/Users/x/a/b"]);
        assert_eq!(column_paths("/", h), ["/"]);
        assert_eq!(column_paths("/etc/ssh", h), ["/", "/etc", "/etc/ssh"]);
        // A sibling that merely shares the prefix is not inside home.
        assert_eq!(column_paths("/Users/xy", h), ["/", "/Users", "/Users/xy"]);
    }
}
