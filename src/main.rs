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
#[cfg(feature = "shot")]
mod shot;

use gpui::{App, AppContext as _, Bounds, KeyBinding, WindowBounds, WindowOptions, px, size};
use store::Store;
use ui::terminal::{self, TerminalView};

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let store = cx.new(|cx| Store::new(cx).expect("could not open the store"));
        cx.bind_keys([
            KeyBinding::new("cmd-c", terminal::Copy, Some("Terminal")),
            KeyBinding::new("cmd-v", terminal::Paste, Some("Terminal")),
            KeyBinding::new("cmd-a", terminal::SelectAll, Some("Terminal")),
            KeyBinding::new("cmd-k", terminal::Clear, Some("Terminal")),
        ]);
        let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
        // A self-portrait run must never take the keyboard away from whoever is at the machine.
        let quiet = cfg!(feature = "shot") && std::env::var_os("TERMINAL_RS_SHOT").is_some();
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), show: !quiet, focus: !quiet, ..Default::default() };
        cx.open_window(options, move |window, cx| {
            let id = store.update(cx, |s, cx| s.open_terminal(None, "", "", cx)).expect("no terminal");
            let view = cx.new(|cx| TerminalView::new(store.clone(), id, window, cx).unwrap());
            let handle = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&handle, cx);
            #[cfg(feature = "shot")]
            shot::arm(store.clone(), window, cx);
            view
        })
        .detach();
        if !quiet {
            cx.activate(true);
        }
    });
}
