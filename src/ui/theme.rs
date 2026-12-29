//! Colours, type scale and icons for everything that is not the terminal grid.
//!
//! One small set of tokens, copied from the app this one replaces so the two look alike, and
//! pushed into the component library's theme so inputs, menus and dialogs match the chrome
//! around them. The terminal's own 16 colours live in `palette` and never follow any of this.

use crate::palette;
use crate::settings::{Settings, ThemePref};
use gpui::{App, Global, Hsla, Rems, SharedString, Window, WindowAppearance, px, rems, rgb};
use gpui_kit::component::{Icon, Theme, ThemeMode};

#[derive(Clone, Copy)]
pub struct Tok {
    pub bg: Hsla,
    pub raised: Hsla,
    pub sunken: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub brand: Hsla,
    pub brand_on: Hsla,
    pub danger: Hsla,
    pub ok: Hsla,
    pub pinned: Hsla,
    pub tab_track: Hsla,
    pub tab_on: Hsla,
}

impl Global for Tok {}

fn h(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// `#rgb` or `#rrggbb`; anything else means "use the theme's colour".
pub fn parse_hex(text: &str) -> Option<Hsla> {
    let hex = text.trim().strip_prefix('#')?;
    let full = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 => hex.to_string(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok().map(h)
}


fn tokens(dark: bool, s: &Settings) -> Tok {
    let mut t = if dark {
        Tok {
            bg: h(0x0a0a0a),
            raised: h(0x171717),
            sunken: h(0x131313),
            hover: h(0x262626),
            active: h(0x333333),
            border: h(0x2a2a2a),
            text: h(0xfafafa),
            muted: h(0xa1a1a1),
            faint: h(0x737373),
            brand: h(0x8ec5ff),
            brand_on: h(0x0f1a2a),
            danger: h(0xff6467),
            ok: h(0x00bc7d),
            pinned: h(0xf0b451),
            tab_track: h(0x262626),
            tab_on: h(0x333333),
        }
    } else {
        Tok {
            bg: h(0xffffff),
            raised: h(0xffffff),
            sunken: h(0xf5f5f5),
            hover: h(0xefefef),
            active: h(0xe5e5e5),
            border: h(0xe5e5e5),
            text: h(0x0a0a0a),
            muted: h(0x737373),
            faint: h(0x939393),
            brand: h(0x1c398e),
            brand_on: h(0xeff6ff),
            danger: h(0xe7000b),
            ok: h(0x009966),
            pinned: h(0xcf8a16),
            tab_track: h(0xe5e5e5),
            tab_on: h(0xffffff),
        }
    };
    t.text = parse_hex(&s.text_color).unwrap_or(t.text);
    t.muted = parse_hex(&s.muted_text_color).unwrap_or(t.muted);
    t.faint = parse_hex(&s.faint_text_color).unwrap_or(t.faint);
    t
}

/// Applies the settings to the whole app. Cheap enough to call on every settings change.
pub fn apply(s: &Settings, window: Option<&mut Window>, cx: &mut App) {
    let dark = match s.theme {
        ThemePref::Dark => true,
        ThemePref::Light => false,
        ThemePref::System => matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
    };
    palette::set_dark(dark);
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    let t = tokens(dark, s);
    cx.set_global(t);
    let (ui_font, mono_font, size) = (s.ui_font_family.clone(), s.mono_font_family.clone(), s.ui_font_size);
    Theme::update(cx, |theme| {
        let c = &mut theme.colors;
        c.background = t.bg;
        c.foreground = t.text;
        c.border = t.border;
        c.input = t.border;
        c.muted = t.hover;
        c.muted_foreground = t.muted;
        c.accent = t.hover;
        c.accent_foreground = t.text;
        c.popover = t.raised;
        c.popover_foreground = t.text;
        c.primary = t.brand;
        c.primary_hover = t.brand.opacity(0.9);
        c.primary_active = t.brand.opacity(0.8);
        c.primary_foreground = t.brand_on;
        c.button_primary = t.brand;
        c.button_primary_hover = t.brand.opacity(0.9);
        c.button_primary_active = t.brand.opacity(0.8);
        c.button_primary_foreground = t.brand_on;
        c.ring = t.brand;
        c.list_hover = t.hover;
        c.list_active = t.active;
        c.danger = t.danger;
        c.success = t.ok;
        // The rem is the interface text size: type scales with it, borders and icons do not.
        theme.font_size = px(size.clamp(11., 22.));
        theme.notification.placement = gpui::Anchor::BottomRight;
        theme.notification.margins.bottom = px(40.);
        // Always assigned, so clearing the field really goes back to the default.
        theme.font_family = if ui_font.is_empty() { ".SystemUIFont".into() } else { ui_font.into() };
        theme.mono_font_family = if mono_font.is_empty() { crate::ui::terminal::DEFAULT_MONO.into() } else { mono_font.into() };
        c.title_bar = t.sunken;
        c.title_bar_border = t.border;
    });
    if let Some(window) = window {
        window.refresh();
    } else {
        cx.refresh_windows();
    }
}

/// Whether two settings would paint the same chrome.
pub fn same_look(a: &Settings, b: &Settings) -> bool {
    (a.theme, &a.ui_font_family, &a.mono_font_family, a.ui_font_size, &a.text_color, &a.muted_text_color, &a.faint_text_color)
        == (b.theme, &b.ui_font_family, &b.mono_font_family, b.ui_font_size, &b.text_color, &b.muted_text_color, &b.faint_text_color)
}

/// A font size given in the px it has at the default interface text size.
pub fn fs(at_16: f32) -> Rems {
    rems(at_16 / 16.)
}

/// Any Lucide icon by its file name.
pub fn icon(name: &str) -> Icon {
    Icon::default().path(SharedString::from(format!("icons/{name}.svg")))
}

pub const PROJECT_COLORS: [&str; 8] = ["#ef4444", "#f97316", "#eab308", "#22c55e", "#14b8a6", "#3b82f6", "#8b5cf6", "#ec4899"];

pub const PROJECT_ICONS: [&str; 28] = [
    "terminal", "folder", "code", "server", "database", "globe", "cloud", "smartphone", "layers", "blocks", "box", "rocket", "zap", "flame",
    "sparkles", "star", "heart", "palette", "users", "bot", "briefcase", "wrench", "cog", "chart", "cart", "flask", "gamepad", "cap",
];

/// Stored icon key → Lucide file. Unknown keys fall back to the terminal glyph, so a key
/// this build does not know is a plain icon instead of a hole.
pub fn project_icon(key: Option<&str>) -> &'static str {
    match key.unwrap_or("") {
        "chart" => "chart-bar",
        "cart" => "shopping-cart",
        "flask" => "flask-conical",
        "gamepad" => "gamepad-2",
        "cap" => "graduation-cap",
        other => PROJECT_ICONS.iter().find(|k| **k == other).copied().unwrap_or("terminal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_and_rejects_junk() {
        assert_eq!(parse_hex("#ff8800"), Some(h(0xff8800)));
        assert_eq!(parse_hex("#f80"), Some(h(0xff8800)));
        assert!(parse_hex("").is_none());
        assert!(parse_hex("ff8800").is_none());
        assert!(parse_hex("#ff88").is_none());
        assert!(parse_hex("#gggggg").is_none());
    }

    #[test]
    fn unknown_project_icons_fall_back() {
        assert_eq!(project_icon(None), "terminal");
        assert_eq!(project_icon(Some("nope")), "terminal");
        assert_eq!(project_icon(Some("cap")), "graduation-cap");
        assert_eq!(project_icon(Some("rocket")), "rocket");
    }
}
