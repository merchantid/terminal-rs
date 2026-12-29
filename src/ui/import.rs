//! "Add Folder": scan one level under a path for git repositories and file many at once.

use crate::paths::{home, tilde};
use crate::projects::{self, Candidate};
use crate::store::Store;
use crate::ui::theme::{Tok, fs};
use crate::ui::workspace::item;
use gpui::AppContext as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _};
use std::collections::HashSet;

/// Past this many new repositories nothing is pre-ticked: adding 120 folders should be a
/// decision, not the default.
const AUTO_CHECK: usize = 25;

pub struct ImportView {
    store: Entity<Store>,
    /// Set when the dialog was opened from one project's menu.
    fixed: Option<i64>,
    /// `None` means "a new project", named by `new_name`.
    target: Option<i64>,
    new_name: Entity<InputState>,
    root: Entity<InputState>,
    filter: Entity<InputState>,
    found: Vec<(Candidate, Vec<String>)>,
    picked: HashSet<String>,
    scanning: bool,
    _subscriptions: Vec<Subscription>,
}

pub fn open(store: Entity<Store>, fixed: Option<i64>, active: Option<i64>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ImportView::new(store, fixed, active, window, cx));
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(512.)).title("Add Folder").child(view.clone()));
}

/// Paths already filed under the project folders would be added to.
fn taken(store: &Store, target: Option<i64>) -> HashSet<String> {
    target.and_then(|id| store.project(id)).map(|p| p.folders.iter().map(|f| f.path.clone()).collect()).unwrap_or_default()
}

/// Which of the scanned folders start ticked.
pub fn auto_pick(found: &[String], taken: &HashSet<String>) -> HashSet<String> {
    let fresh: Vec<&String> = found.iter().filter(|p| !taken.contains(*p)).collect();
    if fresh.len() <= AUTO_CHECK { fresh.into_iter().cloned().collect() } else { HashSet::new() }
}

impl ImportView {
    fn new(store: Entity<Store>, fixed: Option<i64>, active: Option<i64>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start = Some(home().join("project")).filter(|p| p.is_dir()).unwrap_or_else(home);
        let root = cx.new(|cx| InputState::new(window, cx).placeholder("~/project").default_value(tilde(&start.to_string_lossy())));
        let new_name = cx.new(|cx| InputState::new(window, cx).placeholder("New project name"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name…"));
        let subscriptions = vec![
            cx.subscribe(&root, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.scan(cx);
                }
            }),
            cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        let target = fixed.or(active).filter(|id| store.read(cx).project(*id).is_some());
        let mut this = Self { store, fixed, target, new_name, root, filter, found: Vec::new(), picked: HashSet::new(), scanning: false, _subscriptions: subscriptions };
        this.scan(cx);
        this
    }

    fn root_path(&self, cx: &App) -> String {
        let typed = self.root.read(cx).value().trim().to_string();
        match typed.strip_prefix('~') {
            Some(rest) => format!("{}{rest}", home().to_string_lossy()),
            None => typed,
        }
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        let root = self.root_path(cx);
        self.scanning = true;
        cx.notify();
        // Off the main thread: a branch lookup per repository, times a hundred repositories.
        let scan = cx.background_spawn(async move {
            projects::scan_for_projects(&root).into_iter().map(|c| { let scripts = projects::read_scripts(&c.path); (c, scripts) }).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let found = scan.await;
            let _ = this.update(cx, |this, cx| {
                let paths: Vec<String> = found.iter().map(|(c, _)| c.path.clone()).collect();
                this.picked = auto_pick(&paths, &taken(this.store.read(cx), this.target));
                this.found = found;
                this.scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Scan".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let text = tilde(&path.to_string_lossy());
                let _ = this.update_in(cx, |this, window, cx| {
                    this.root.update(cx, |root, cx| root.set_value(text, window, cx));
                    this.scan(cx);
                });
            }
        })
        .detach();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_name.read(cx).value().trim().to_string();
        let paths: Vec<String> = self.found.iter().map(|(c, _)| c.path.clone()).filter(|p| self.picked.contains(p)).collect();
        let target = self.target;
        // A new project with no name takes the scanned folder's: "New project" five times
        // over is a list nobody can read.
        let name = if target.is_none() && name.is_empty() { crate::paths::basename(&self.root_path(cx)).to_string() } else { name };
        self.store.update(cx, |store, cx| store.add_folders(target, &name, &paths, cx));
        window.close_dialog(cx);
    }
}

impl Render for ImportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let this = cx.entity().downgrade();
        let store = self.store.read(cx);
        let projects: Vec<(i64, String)> = store.projects.iter().map(|p| (p.id, p.name.clone())).collect();
        let already = taken(store, self.target);
        let target_name = self.target.and_then(|id| store.project(id)).map(|p| p.name.clone());
        let needle = self.filter.read(cx).value().to_lowercase();
        let shown: Vec<&(Candidate, Vec<String>)> = self.found.iter().filter(|(c, _)| needle.is_empty() || c.name.to_lowercase().contains(&needle)).collect();
        let shown_paths: Vec<String> = shown.iter().map(|(c, _)| c.path.clone()).filter(|p| !already.contains(p)).collect();
        let count = self.found.iter().filter(|(c, _)| self.picked.contains(&c.path)).count();
        let chosen = self.target;

        let rows = shown.iter().map(|(c, scripts)| {
            let (path, here) = (c.path.clone(), already.contains(&c.path));
            let detail = match scripts.len() {
                0 => c.branch.clone().unwrap_or_else(|| "—".into()),
                _ => format!("{} · {}", c.branch.as_deref().unwrap_or("—"), scripts.iter().take(3).cloned().collect::<Vec<_>>().join(", ")),
            };
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1p5()
                .when(here, |el| el.opacity(0.45))
                .child(Checkbox::new(gpui::SharedString::from(c.path.clone())).checked(here || self.picked.contains(&c.path)).disabled(here).on_click(cx.listener(
                    move |this, on: &bool, _, cx| {
                        if *on { this.picked.insert(path.clone()) } else { this.picked.remove(&path) };
                        cx.notify();
                    },
                )))
                .child(div().flex_1().min_w_0().child(div().truncate().text_size(fs(14.)).child(c.name.clone())).child(div().truncate().text_size(fs(11.)).text_color(t.muted).child(detail)))
                .when(here, |el| el.child(div().text_size(fs(11.)).text_color(t.faint).child("in this project")))
        });

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_size(fs(13.)).text_color(t.muted).child("Folders with a .git one level below this path."))
            .when(self.fixed.is_none(), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_size(fs(13.)).child("Add to project"))
                        .child(Button::new("target").small().outline().label(target_name.unwrap_or_else(|| "+ New project".into())).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                            let pick = |target: Option<i64>, label: String| {
                                item(&this, label, move |this: &mut ImportView, _, cx| {
                                    this.target = target;
                                    let paths: Vec<String> = this.found.iter().map(|(c, _)| c.path.clone()).collect();
                                    this.picked = auto_pick(&paths, &taken(this.store.read(cx), target));
                                    cx.notify();
                                })
                                .checked(chosen == target)
                            };
                            projects.iter().fold(menu.min_w(px(240.)), |menu, (id, name)| menu.item(pick(Some(*id), name.clone()))).separator().item(pick(None, "+ New project".into()))
                        }))
                        .when(self.target.is_none(), |el| el.child(div().flex_1().child(Input::new(&self.new_name).small()))),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.root).small()))
                    .child(Button::new("browse").small().outline().label("Browse…").on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))))
                    .child(Button::new("rescan").small().label("Rescan").disabled(self.scanning).on_click(cx.listener(|this, _, _, cx| this.scan(cx)))),
            )
            .when(self.found.len() > AUTO_CHECK, |el| {
                el.child(div().flex().items_center().gap_2().child(div().flex_1().child(Input::new(&self.filter).small())).child(div().text_size(fs(11.)).text_color(t.faint).child(format!("{} repos", self.found.len()))).child(
                    Button::new("select-shown").small().ghost().label("Select shown").on_click(cx.listener(move |this, _, _, cx| {
                        this.picked.extend(shown_paths.iter().cloned());
                        cx.notify();
                    })),
                ))
            })
            .child(
                div().id("candidates").max_h(px(320.)).overflow_y_scroll().rounded_md().border_1().border_color(t.border).map(|el| {
                    if self.scanning {
                        el.child(div().p_3().text_size(fs(13.)).text_color(t.faint).child("Scanning…"))
                    } else if self.found.is_empty() {
                        el.child(div().p_3().text_size(fs(13.)).text_color(t.faint).child("No repositories under that path."))
                    } else {
                        el.children(rows)
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").small().ghost().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(
                        Button::new("add")
                            .small()
                            .primary()
                            .label(format!("Add {count} folder{}", if count == 1 { "" } else { "s" }))
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn few_new_folders_are_ticked_many_are_not() {
        let found: Vec<String> = (0..10).map(|i| format!("/p/{i}")).collect();
        let taken: HashSet<String> = ["/p/0".to_string()].into();
        let picked = auto_pick(&found, &taken);
        assert_eq!(picked.len(), 9);
        assert!(!picked.contains("/p/0"));

        let many: Vec<String> = (0..40).map(|i| format!("/p/{i}")).collect();
        assert!(auto_pick(&many, &HashSet::new()).is_empty());
    }
}
