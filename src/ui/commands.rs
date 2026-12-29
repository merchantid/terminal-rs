//! Command history, twice: the ⌘P palette and the Command page.
//!
//! Both are the same query with different chrome, so they are one view. Picking a row never
//! runs it — the text is typed at the prompt and the reader presses Enter themselves.

use crate::history::{self, HistoryEntry, HistoryQuery, HistorySort};
use crate::paths::{now_ms, tilde};
use crate::store::Store;
use crate::ui::theme::{Tok, fs, icon};
use crate::ui::workspace::{project_mark, row_button};
use gpui::AppContext as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClipboardItem, Context, Div, Entity, EventEmitter, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _};
use std::ops::Range;

pub enum CommandsEvent {
    Insert(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    All,
    Pinned,
    Folder,
    Project(i64),
}

pub struct Commands {
    store: Entity<Store>,
    palette: bool,
    input: Entity<InputState>,
    sort: HistorySort,
    scope: Scope,
    /// The project the palette searches within; history without a project always shows.
    project: Option<i64>,
    rows: Vec<HistoryEntry>,
    selected: usize,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CommandsEvent> for Commands {}

/// `now`, `5m ago`, `3h ago`, `2d ago`, `4mo ago`.
pub fn long_ago(at_ms: i64, now: i64) -> String {
    let minutes = (now - at_ms).max(0) / 60_000;
    match minutes {
        0 => "now".into(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        1440..=43_199 => format!("{}d ago", minutes / 1440),
        _ => format!("{}mo ago", minutes / 43_200),
    }
}

impl Commands {
    pub fn new(store: Entity<Store>, palette: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search commands…"));
        let subscriptions = vec![cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.reload(cx),
            InputEvent::PressEnter { .. } => this.pick(this.selected, cx),
            _ => {}
        })];
        Self { store, palette, input, sort: HistorySort::Frecency, scope: Scope::All, project: None, rows: Vec::new(), selected: 0, scroll: UniformListScrollHandle::new(), _subscriptions: subscriptions }
    }

    /// Called each time it comes on screen: the history moved on while it was away.
    pub fn open(&mut self, project: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        self.project = project;
        self.input.update(cx, |input, cx| input.focus(window, cx));
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let (project_id, cwd, sort) = if self.palette {
            (self.project, None, self.sort)
        } else {
            match self.scope {
                Scope::All => (None, None, self.sort),
                Scope::Pinned => (None, None, HistorySort::Pinned),
                Scope::Folder => (None, store.active_session().map(|s| s.cwd.clone()), self.sort),
                Scope::Project(id) => (Some(id), None, self.sort),
            }
        };
        let query = HistoryQuery { project_id, cwd, sort, q: self.input.read(cx).value().to_string(), limit: if self.palette { 150 } else { 500 } };
        self.rows = history::list_history(&store.conn, &query);
        self.selected = 0;
        self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    }

    fn pick(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(index) {
            cx.emit(CommandsEvent::Insert(row.text.clone()));
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.selected = (self.selected as isize + by).clamp(0, self.rows.len() as isize - 1) as usize;
        self.scroll.scroll_to_item(self.selected, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    fn keys(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "down" => self.step(1, cx),
            "up" => self.step(-1, cx),
            "pagedown" => self.step(10, cx),
            "pageup" => self.step(-10, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn set_pinned(&mut self, id: i64, pinned: bool, cx: &mut Context<Self>) {
        history::set_pinned(&self.store.read(cx).conn, id, pinned);
        // In place: a reload would re-sort the list under the pointer.
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
            row.pinned = pinned;
        }
        cx.notify();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        history::delete_command(&self.store.read(cx).conn, id);
        self.rows.retain(|r| r.id != id);
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        cx.notify();
    }

    fn chips(&self, t: Tok, cx: &mut Context<Self>) -> Div {
        let mut options = vec![("Relevant", HistorySort::Frecency), ("Most run", HistorySort::Count), ("Recent", HistorySort::Recent)];
        if self.palette {
            options.push(("Pinned", HistorySort::Pinned));
        }
        div().flex().items_center().gap_1().children(options.into_iter().map(|(label, sort)| {
            div()
                .id(label)
                .px_2()
                .py(px(2.))
                .rounded_md()
                .text_size(fs(11.))
                .map(|el| if sort == self.sort { el.bg(t.active).text_color(t.text) } else { el.text_color(t.muted).hover(|s| s.bg(t.hover)) })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sort = sort;
                    this.reload(cx);
                }))
        }))
    }

    fn rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let t = *cx.global::<Tok>();
        let mono = cx.theme().mono_font_family.clone();
        let now = now_ms();
        let palette = self.palette;
        range
            .filter_map(|index| {
                let row = self.rows.get(index)?;
                let (id, pinned, text) = (row.id, row.pinned, row.text.clone());
                let hover = |button: Stateful<Div>| button.invisible().group_hover("command", |s| s.visible());
                let failed = (row.fail_count > 0).then(|| format!("{} failed", row.fail_count));
                Some(
                    div()
                        .id(("command", id as u64))
                        .group("command")
                        .flex()
                        .items_center()
                        .gap_3()
                        .w_full()
                        .h(px(30.))
                        .px_4()
                        .map(|el| if palette && index == self.selected { el.bg(t.active) } else { el.hover(|s| s.bg(t.hover)) })
                        .when(!palette, |el| el.border_b_1().border_color(t.border.opacity(0.5)))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .font_family(mono.clone())
                                .text_size(fs(12.5))
                                .when(row.fail_count > 0 && palette, |el| el.text_color(t.muted))
                                // History keeps multi-line commands whole; a row shows them on one line.
                                .child(row.text.replace('\n', " ⏎ ")),
                        )
                        .when(!palette, |el| {
                            el.child(div().w(px(160.)).flex_none().truncate().text_right().text_size(fs(11.)).text_color(t.faint).child(row.cwd.as_deref().map(tilde).unwrap_or_else(|| "—".into())))
                        })
                        .when_some(failed.clone().filter(|_| palette), |el, failed| el.child(div().flex_none().text_size(fs(10.)).text_color(t.danger).child(failed)))
                        .child(div().w(px(if palette { 36. } else { 56. })).flex_none().text_right().text_size(fs(if palette { 10. } else { 11. })).text_color(t.muted).child(format!("{}×", row.run_count)))
                        .when(!palette, |el| el.child(div().w(px(64.)).flex_none().text_size(fs(11.)).text_color(t.danger).child(failed.unwrap_or_default())))
                        .child(
                            div()
                                .w(px(if palette { 48. } else { 72. }))
                                .flex_none()
                                .text_right()
                                .text_size(fs(if palette { 10. } else { 11. }))
                                .text_color(t.faint)
                                .child(if palette { crate::ui::sidebar::ago(row.last_run_at, now) } else { long_ago(row.last_run_at, now) }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .when(!palette, |el| {
                                    el.child(hover(row_button(("copy", id as u64), "copy", "Copy", t)).on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                    }))
                                })
                                .child(
                                    row_button(("pin", id as u64), "pin", if pinned { "Unpin" } else { "Pin" }, t)
                                        .map(|el| if pinned { el.text_color(t.pinned) } else { hover(el) })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.set_pinned(id, !pinned, cx);
                                        })),
                                )
                                .child(hover(row_button(("forget", id as u64), "trash", "Remove from history", t)).on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.delete(id, cx);
                                }))),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.pick(index, cx))),
                )
            })
            .collect()
    }

    fn list(&self, t: Tok, cx: &mut Context<Self>) -> AnyElement {
        if self.rows.is_empty() {
            return div().py_8().flex().justify_center().text_size(fs(13.)).text_color(t.faint).child("No matching commands.").into_any_element();
        }
        uniform_list("commands", self.rows.len(), cx.processor(Self::rows)).track_scroll(&self.scroll).size_full().into_any_element()
    }

    fn rail(&self, t: Tok, cx: &mut Context<Self>) -> Div {
        let store = self.store.read(cx);
        let entry = |id: gpui::ElementId, scope: Scope, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .mx_2()
                .px_2()
                .py_1()
                .rounded_md()
                .text_size(fs(12.5))
                .map(|el| if on { el.bg(t.active).text_color(t.text) } else { el.text_color(t.muted).hover(|s| s.bg(t.hover)) })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.scope = scope;
                    this.reload(cx);
                }))
        };
        let mut rail = div()
            .w(px(208.))
            .flex_none()
            .h_full()
            .py_3()
            .bg(t.sunken)
            .border_r_1()
            .border_color(t.border)
            .child(div().px_4().pb_2().text_size(fs(13.)).font_semibold().child("Commands"))
            .child(entry("all".into(), Scope::All, self.scope == Scope::All).child("All commands"))
            .child(entry("pinned".into(), Scope::Pinned, self.scope == Scope::Pinned).child("Pinned"))
            .when(store.active_session().is_some(), |el| el.child(entry("folder".into(), Scope::Folder, self.scope == Scope::Folder).child("Current folder")));
        if !store.projects.is_empty() {
            rail = rail.child(div().px_4().pt_3().pb_1().text_size(fs(10.)).font_semibold().text_color(t.faint).child("PROJECTS")).children(
                store
                    .projects
                    .iter()
                    .map(|p| entry(("scope", p.id as u64).into(), Scope::Project(p.id), self.scope == Scope::Project(p.id)).child(project_mark(p, t)).child(div().truncate().child(p.name.clone()))),
            );
        }
        rail
    }
}

impl Render for Commands {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let count = self.rows.len();
        if self.palette {
            return div()
                .flex()
                .flex_col()
                .capture_key_down(cx.listener(Self::keys))
                .child(div().p_2().child(Input::new(&self.input).appearance(false).prefix(icon("search").size_4().text_color(t.faint))))
                .child(div().px_3().pb_2().border_b_1().border_color(t.border).child(self.chips(t, cx)))
                .child(div().h(px(384.)).py_1().child(self.list(t, cx)));
        }
        div()
            .size_full()
            .flex()
            .bg(t.bg)
            .capture_key_down(cx.listener(Self::keys))
            .child(self.rail(t, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_3()
                            .px_4()
                            .py(px(10.))
                            .border_b_1()
                            .border_color(t.border)
                            .child(div().w(px(448.)).child(Input::new(&self.input).small().cleanable(true).prefix(icon("search").size_4().text_color(t.faint))))
                            .child(self.chips(t, cx))
                            .child(div().flex_1())
                            .child(div().text_size(fs(11.5)).text_color(t.faint).child(format!("{count} command{}", if count == 1 { "" } else { "s" }))),
                    )
                    .child(div().flex_1().min_h_0().child(self.list(t, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::long_ago;

    #[test]
    fn long_ago_reaches_months() {
        let (now, day) = (400 * 86_400_000, 86_400_000);
        assert_eq!(long_ago(now, now), "now");
        assert_eq!(long_ago(now - 90 * 60_000, now), "1h ago");
        assert_eq!(long_ago(now - 29 * day, now), "29d ago");
        assert_eq!(long_ago(now - 65 * day, now), "2mo ago");
    }
}
