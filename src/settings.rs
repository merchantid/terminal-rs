use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    System,
    Light,
    Dark,
}

/// Which list the sidebar shows. Command is not one of them: managing what you have run
/// is a table, not a rail, so it took the main pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarPanel {
    Active,
    Project,
    Bookmark,
    History,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InspectorTab {
    Info,
    Command,
    Preset,
}

/// Everything remembered between launches, layout included: a window that reopens with the
/// sidebar you closed and the width you dragged is the difference between a tool and a demo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub theme: ThemePref,
    /// Terminal font size.
    pub font_size: f32,
    pub run_in_tray: bool,
    pub auto_update: bool,
    pub sidebar_open: bool,
    pub inspector_open: bool,
    pub sidebar_panel: SidebarPanel,
    pub inspector_tab: InspectorTab,
    pub sidebar_width: f32,
    pub inspector_width: f32,
    pub browse_column_width: f32,
    pub browse_path: String,
    /// The rail's "No project" group, folded away. It is a group like any other.
    pub loose_collapsed: bool,
    /// Announce a finished command only when it failed or outlasted `notify_after_ms`;
    /// without the second condition every `git status` is a notification.
    pub notify_enabled: bool,
    pub notify_after_ms: i64,
    /// Appearance overrides. Empty / 0 means "leave the default alone".
    pub ui_font_family: String,
    pub mono_font_family: String,
    pub ui_font_size: f32,
    pub ui_font_weight: f32,
    pub ui_font_weight_bold: f32,
    pub text_color: String,
    pub muted_text_color: String,
    pub faint_text_color: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePref::System,
            font_size: 13.0,
            run_in_tray: true,
            auto_update: true,
            sidebar_open: true,
            inspector_open: false,
            sidebar_panel: SidebarPanel::Active,
            inspector_tab: InspectorTab::Info,
            sidebar_width: 260.0,
            inspector_width: 300.0,
            browse_column_width: 224.0,
            browse_path: String::new(),
            loose_collapsed: false,
            notify_enabled: true,
            notify_after_ms: 10_000,
            ui_font_family: String::new(),
            mono_font_family: String::new(),
            ui_font_size: 16.0,
            ui_font_weight: 400.0,
            ui_font_weight_bold: 700.0,
            text_color: String::new(),
            muted_text_color: String::new(),
            faint_text_color: String::new(),
        }
    }
}
