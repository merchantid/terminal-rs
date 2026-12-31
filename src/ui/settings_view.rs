//! Settings. No Save button: every control writes straight through, and the window behind
//! the dialog is the preview.

use crate::settings::{Settings, ThemePref};
use crate::store::Store;
use crate::ui::theme::{self, Tok, fs, icon};
use crate::ui::workspace::{SHORTCUTS, item, kbd};
use gpui::AppContext as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, WindowExt as _};

#[derive(Clone, Copy, PartialEq)]
enum Section {
    General,
    Appearance,
    Shortcuts,
    About,
}

/// The text fields, by what they write. One list drives creation, commit and reset.
#[derive(Clone, Copy, PartialEq)]
enum Field {
    NotifySeconds,
    TerminalSize,
    UiFont,
    MonoFont,
    Text,
    Muted,
    Faint,
}

const FIELDS: [(Field, &str); 7] = [
    (Field::NotifySeconds, "10"),
    (Field::TerminalSize, "13"),
    (Field::UiFont, "System default"),
    (Field::MonoFont, "System default"),
    (Field::Text, "theme"),
    (Field::Muted, "theme"),
    (Field::Faint, "theme"),
];

const WEIGHTS: [(f32, &str); 4] = [(300., "Light (300)"), (400., "Normal (400)"), (500., "Medium (500)"), (600., "Semibold (600)")];
const BOLD_WEIGHTS: [(f32, &str); 5] = [(500., "Medium (500)"), (600., "Semibold (600)"), (700., "Bold (700)"), (800., "Extrabold (800)"), (900., "Black (900)")];

fn shown(field: Field, s: &Settings) -> String {
    match field {
        Field::NotifySeconds => (s.notify_after_ms / 1000).to_string(),
        Field::TerminalSize => s.font_size.to_string(),
        Field::UiFont => s.ui_font_family.clone(),
        Field::MonoFont => s.mono_font_family.clone(),
        Field::Text => s.text_color.clone(),
        Field::Muted => s.muted_text_color.clone(),
        Field::Faint => s.faint_text_color.clone(),
    }
}

/// Writes one field's text into the settings. Out-of-range numbers are clamped, and a
/// colour that is not a hex colour is dropped — a typo must not blank the whole interface.
fn commit(field: Field, text: &str, s: &mut Settings) {
    let text = text.trim();
    match field {
        Field::NotifySeconds => s.notify_after_ms = text.parse::<i64>().ok().filter(|n| *n > 0).unwrap_or(10).clamp(1, 600) * 1000,
        Field::TerminalSize => s.font_size = text.parse::<f32>().ok().filter(|n| *n > 0.).unwrap_or(13.).clamp(9., 24.),
        Field::UiFont => s.ui_font_family = text.to_string(),
        Field::MonoFont => s.mono_font_family = text.to_string(),
        Field::Text | Field::Muted | Field::Faint => {
            let value = if theme::parse_hex(text).is_some() { text.to_string() } else { String::new() };
            match field {
                Field::Text => s.text_color = value,
                Field::Muted => s.muted_text_color = value,
                _ => s.faint_text_color = value,
            }
        }
    }
}

pub struct SettingsView {
    store: Entity<Store>,
    section: Section,
    inputs: Vec<(Field, Entity<InputState>)>,
    /// Asked once, at open: it shells out to `codesign`, which has no business running
    /// on every frame.
    self_updates: bool,
    checking: bool,
    /// What the last manual check said. `None` until one is asked for.
    status: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

pub fn open(store: Entity<Store>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| SettingsView::new(store, window, cx));
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(704.)).p_0().child(view.clone()));
}

impl SettingsView {
    fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = store.read(cx).settings.clone();
        let mut subscriptions = Vec::new();
        let inputs = FIELDS
            .iter()
            .map(|(field, placeholder)| {
                let field = *field;
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(*placeholder).default_value(shown(field, &settings)));
                // On Enter or on leaving the field, not per keystroke: half a font name is
                // not a font, and applying it would flash the fallback on every letter.
                subscriptions.push(cx.subscribe_in(&input, window, move |this: &mut Self, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        let text = input.read(cx).value().to_string();
                        this.change(cx, |s| commit(field, &text, s));
                        this.sync(window, cx);
                    }
                }));
                (field, input)
            })
            .collect();
        subscriptions.push(cx.observe(&store, |_, _, cx| cx.notify()));
        Self {
            store,
            section: Section::General,
            inputs,
            self_updates: crate::update::self_updates(),
            checking: false,
            status: None,
            _subscriptions: subscriptions,
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Settings)) {
        self.store.update(cx, |store, cx| store.update_settings(cx, f));
    }

    /// Puts what was actually saved back into the fields — the clamped number, the dropped colour.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings.clone();
        for (field, input) in &self.inputs {
            let value = shown(*field, &settings);
            if input.read(cx).value() != value.as_str() {
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
    }

    fn input(&self, field: Field) -> &Entity<InputState> {
        &self.inputs.iter().find(|(f, _)| *f == field).expect("every field has an input").1
    }

    fn general(&self, s: &Settings, t: Tok, cx: &mut Context<Self>) -> Div {
        div()
            .child(heading("General"))
            .child(line(
                "Update automatically",
                "Downloads new versions in the background and installs them when you quit.",
                Switch::new("update").checked(s.auto_update).on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.change(cx, |s| s.auto_update = on);
                })),
                t,
            ))
            .child(line(
                "Keep running in the background",
                "Closing the window does not kill running shells. Click the Dock icon to come back.",
                Switch::new("tray").checked(s.run_in_tray).on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.change(cx, |s| s.run_in_tray = on);
                })),
                t,
            ))
            .child(line(
                "Notify when a command finishes",
                "Only ones that failed, or ran longer than the threshold below.",
                Switch::new("notify").checked(s.notify_enabled).on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.change(cx, |s| s.notify_enabled = on);
                })),
                t,
            ))
            .child(line(
                "Notify after",
                "Seconds a command must run to be worth announcing.",
                div().w(px(64.)).when(!s.notify_enabled, |el| el.opacity(0.4)).child(Input::new(self.input(Field::NotifySeconds)).small().disabled(!s.notify_enabled)),
                t,
            ))
            .child(line("Terminal font size", "9 to 24.", div().w(px(64.)).child(Input::new(self.input(Field::TerminalSize)).small()), t))
    }

    fn appearance(&self, s: &Settings, t: Tok, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let themes = div().flex().gap_2().mb_2().children([(ThemePref::System, "System"), (ThemePref::Light, "Light"), (ThemePref::Dark, "Dark")].map(|(value, label)| {
            div()
                .id(label)
                .flex_1()
                .flex()
                .justify_center()
                .py_1p5()
                .rounded_md()
                .border_1()
                .text_size(fs(13.))
                .map(|el| if s.theme == value { el.border_color(t.brand).bg(t.active) } else { el.border_color(t.border).hover(|s| s.bg(t.hover)) })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.change(cx, |s| s.theme = value)))
        }));
        let weight = |id: &'static str, options: &'static [(f32, &'static str)], current: f32, bold: bool| {
            let this = this.clone();
            let label = options.iter().find(|(w, _)| *w == current).map(|(_, l)| *l).unwrap_or("Custom");
            Button::new(id).small().outline().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                options.iter().fold(menu, |menu, (value, label)| {
                    let value = *value;
                    menu.item(item(&this, *label, move |this: &mut SettingsView, _, cx| this.change(cx, |s| if bold { s.ui_font_weight_bold = value } else { s.ui_font_weight = value })).checked(value == current))
                })
            })
        };
        let color = |field: Field, now: gpui::Hsla| {
            div().flex().items_center().gap_2().child(div().size_6().rounded_md().border_1().border_color(t.border).bg(now)).child(div().w(px(96.)).child(Input::new(self.input(field)).small()))
        };
        let size = s.ui_font_size;
        div()
            .child(heading("Appearance"))
            .child(themes)
            .child(line("Interface font", "Any installed font, by name. Enter to apply.", div().w(px(192.)).child(Input::new(self.input(Field::UiFont)).small()), t))
            .child(line("Mono font", "Code in the UI, and the terminals.", div().w(px(192.)).child(Input::new(self.input(Field::MonoFont)).small()), t))
            .child(line(
                "Interface text size",
                "Scales type only — not borders or icons.",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Button::new("smaller").small().outline().icon(icon("minus")).disabled(size <= 11.).on_click(cx.listener(|this, _, _, cx| this.change(cx, |s| s.ui_font_size = (s.ui_font_size - 1.).max(11.)))))
                    .child(div().w(px(40.)).flex().justify_center().text_size(fs(12.)).child(format!("{size}px")))
                    .child(Button::new("larger").small().outline().icon(icon("plus")).disabled(size >= 22.).on_click(cx.listener(|this, _, _, cx| this.change(cx, |s| s.ui_font_size = (s.ui_font_size + 1.).min(22.))))),
                t,
            ))
            .child(line("Text weight", "Body text across the interface.", weight("weight", &WEIGHTS, s.ui_font_weight, false), t))
            .child(line("Bold weight", "Headings and section titles.", weight("bold-weight", &BOLD_WEIGHTS, s.ui_font_weight_bold, true), t))
            .child(line("Main text", "Titles, values and command text. Hex, empty for the theme’s.", color(Field::Text, t.text), t))
            .child(line("Label text", "Labels and secondary lines", color(Field::Muted, t.muted), t))
            .child(line("Faint text", "Hints and timestamps", color(Field::Faint, t.faint), t))
            .child(div().flex().justify_end().pt_3().child(Button::new("reset").small().outline().label("Reset appearance").on_click(cx.listener(|this, _, window, cx| {
                this.change(cx, |s| {
                    let d = Settings::default();
                    (s.ui_font_family, s.mono_font_family, s.ui_font_size, s.ui_font_weight, s.ui_font_weight_bold) = (d.ui_font_family, d.mono_font_family, d.ui_font_size, d.ui_font_weight, d.ui_font_weight_bold);
                    (s.text_color, s.muted_text_color, s.faint_text_color) = (d.text_color, d.muted_text_color, d.faint_text_color);
                });
                this.sync(window, cx);
            }))))
    }

    /// Which version is running, and the way to ask for a newer one now rather than
    /// waiting for the check that happens at launch and every six hours.
    fn about(&self, t: Tok, cx: &mut Context<Self>) -> Div {
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
        let hint = match (&self.status, self.self_updates) {
            (Some(status), _) => format!("{version} · {status}"),
            // A bundle that cannot replace itself must not offer to: `stage` would answer
            // "nothing new" however old it is.
            (None, false) => format!("{version} · development build, it does not update itself"),
            (None, true) => format!("{version} · installs new versions when you quit"),
        };
        div().child(heading("About")).child(line(
            "Terminal",
            &hint,
            Button::new("check-update")
                .small()
                .outline()
                .label(if self.checking { "Checking…" } else { "Check for updates" })
                .disabled(self.checking || !self.self_updates)
                .on_click(cx.listener(|this, _, _, cx| this.check_now(cx))),
            t,
        ))
    }

    /// The same download the background check does, asked for by hand. It stages the new
    /// bundle; swapping it in still waits for quit, because a restart ends every shell.
    fn check_now(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.checking = true;
        self.status = None;
        let dir = self.store.read(cx).dir.clone();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { crate::update::stage(&dir) }).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.checking = false;
                this.status = Some(match found {
                    Ok(Some(version)) => format!("version {version} downloaded, it installs when you quit").into(),
                    Ok(None) => "up to date".into(),
                    Err(error) => format!("could not check: {error}").into(),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn shortcuts(&self, t: Tok) -> Div {
        let extra = [("Select tab 1–9", "⌘1 … ⌘9"), ("Select group 1–9", "⌃1 … ⌃9"), ("Run preset 1–9", "⌘⇧1 … ⌘⇧9")];
        div().child(heading("Shortcuts")).children(SHORTCUTS.iter().map(|(label, _, keys)| (*label, *keys)).chain(extra).map(|(label, keys)| {
            div().flex().items_center().justify_between().py_2().border_b_1().border_color(t.border).text_size(fs(13.)).child(label).child(kbd(keys, t))
        }))
    }
}

fn heading(text: &str) -> Div {
    div().pb_2().text_size(fs(15.)).font_semibold().child(text.to_string())
}

fn line(label: &str, hint: &str, control: impl IntoElement, t: Tok) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .py_2p5()
        .border_b_1()
        .border_color(t.border)
        .child(div().flex_1().min_w_0().child(div().text_size(fs(13.)).child(label.to_string())).child(div().text_size(fs(12.)).text_color(t.faint).child(hint.to_string())))
        .child(div().flex_none().child(control))
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *cx.global::<Tok>();
        let settings = self.store.read(cx).settings.clone();
        let height = (f32::from(window.viewport_size().height) - 64.).min(480.);
        let nav = [
            (Section::General, "General", "sliders-horizontal"),
            (Section::Appearance, "Appearance", "palette"),
            (Section::Shortcuts, "Shortcuts", "keyboard"),
            (Section::About, "About", "info"),
        ]
        .map(|(value, label, glyph)| {
            div()
                .id(label)
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1p5()
                .rounded_md()
                .text_size(fs(13.))
                .map(|el| if self.section == value { el.bg(t.active).text_color(t.text) } else { el.text_color(t.muted).hover(|s| s.bg(t.hover)) })
                .child(icon(glyph).size(px(15.)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.section = value;
                    cx.notify();
                }))
        });
        let body: AnyElement = match self.section {
            Section::General => self.general(&settings, t, cx).into_any_element(),
            Section::Appearance => self.appearance(&settings, t, cx).into_any_element(),
            Section::Shortcuts => self.shortcuts(t).into_any_element(),
            Section::About => self.about(t, cx).into_any_element(),
        };
        div()
            .flex()
            .h(px(height))
            .rounded_lg()
            .overflow_hidden()
            .child(div().w(px(176.)).flex_none().h_full().p_2().bg(t.sunken).border_r_1().border_color(t.border).children(nav))
            .child(div().id(SharedString::from("settings-body")).flex_1().min_w_0().h_full().overflow_y_scroll().p_5().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_clamps_numbers_and_drops_bad_colours() {
        let mut s = Settings::default();
        commit(Field::NotifySeconds, "5", &mut s);
        assert_eq!(s.notify_after_ms, 5000);
        commit(Field::NotifySeconds, "100000", &mut s);
        assert_eq!(s.notify_after_ms, 600_000);
        commit(Field::NotifySeconds, "", &mut s);
        assert_eq!(s.notify_after_ms, 10_000);
        commit(Field::TerminalSize, "99", &mut s);
        assert_eq!(s.font_size, 24.);
        commit(Field::TerminalSize, "abc", &mut s);
        assert_eq!(s.font_size, 13.);
        commit(Field::Text, " #AABBCC ", &mut s);
        assert_eq!(s.text_color, "#AABBCC");
        commit(Field::Text, "red", &mut s);
        assert_eq!(s.text_color, "");
        commit(Field::MonoFont, "  JetBrains Mono ", &mut s);
        assert_eq!(s.mono_font_family, "JetBrains Mono");
    }
}
