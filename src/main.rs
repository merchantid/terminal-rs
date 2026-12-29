mod ansi;
mod db;
mod history;
mod hook;
mod palette;
mod paths;
mod projects;
mod session;
mod settings;
mod store;
mod ui;

use gpui::{App, AppContext as _, Bounds, KeyBinding, WindowBounds, WindowOptions, px, size};
use store::Store;
use ui::terminal::{self, TerminalView};

fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx: &mut App| {
        gpui_kit::init(cx);
        let store = cx.new(|cx| Store::new(cx).expect("could not open the store"));
        cx.bind_keys([
            KeyBinding::new("cmd-c", terminal::Copy, Some("Terminal")),
            KeyBinding::new("cmd-v", terminal::Paste, Some("Terminal")),
            KeyBinding::new("cmd-a", terminal::SelectAll, Some("Terminal")),
            KeyBinding::new("cmd-k", terminal::Clear, Some("Terminal")),
        ]);
        let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, cx, move |window, cx| {
            let id = store.update(cx, |s, cx| s.open_terminal(None, "", "", cx)).expect("no terminal");
            let view = cx.new(|cx| TerminalView::new(store.clone(), id, window, cx).unwrap());
            let handle = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&handle, cx);
            view
        })
        .detach();
        // The driver runs in the background; taking focus there steals the user's keystrokes.
        if std::env::var_os("GPUI_KIT_DRIVER").is_none() {
            cx.activate(true);
        }
    });
}
