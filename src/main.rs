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
mod update;

use gpui::{App, AppContext as _, Bounds, KeyBinding, Menu, MenuItem, OsAction, WindowBounds, WindowOptions, actions, point, px, size};
use gpui_kit::component::TitleBar;
use store::Store;
use ui::terminal;
use ui::workspace::{self as w, Quit, SHORTCUTS, Workspace};

actions!(app, [Hide, Minimize]);

fn main() {
    // One process owns the database and every PTY. A second copy would read the same rows
    // and delete the first one's tabs as "stale" on boot, so it leaves instead.
    let dir = paths::store_dir();
    let _ = std::fs::create_dir_all(&dir);
    let lock = std::fs::File::create(dir.join("lock")).expect("could not create the lock file");
    if lock.try_lock().is_err() {
        eprintln!("Terminal is already running.");
        return;
    }

    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx: &mut App| {
        // Held for the life of the app; the OS drops the lock when the process ends, however it ends.
        std::mem::forget(lock);
        gpui_kit::init(cx);
        let store = cx.new(|cx| Store::new(cx).expect("could not open the store"));
        let settings = store.read(cx).settings.clone();
        ui::theme::apply(&settings, None, cx);

        let mut keys = vec![
            KeyBinding::new("cmd-c", terminal::Copy, Some("Terminal")),
            KeyBinding::new("cmd-v", terminal::Paste, Some("Terminal")),
            KeyBinding::new("cmd-a", terminal::SelectAll, Some("Terminal")),
            KeyBinding::new("cmd-k", terminal::Clear, Some("Terminal")),
            KeyBinding::new("shift-pageup", terminal::ScrollPageUp, Some("Terminal")),
            KeyBinding::new("shift-pagedown", terminal::ScrollPageDown, Some("Terminal")),
            KeyBinding::new("cmd-home", terminal::ScrollTop, Some("Terminal")),
            KeyBinding::new("cmd-end", terminal::ScrollBottom, Some("Terminal")),
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-m", Minimize, None),
        ];
        // SHORTCUTS holds the labels and keys (Settings lists them too); the actions are
        // paired with them here, in the same order.
        let mut shell = Vec::new();
        macro_rules! shortcuts {
            ($($index:literal => $action:expr),*) => {$(
                keys.push(KeyBinding::new(SHORTCUTS[$index].1, $action, Some("Workspace")));
                shell.push(MenuItem::action(SHORTCUTS[$index].0, $action));
            )*};
        }
        shortcuts!(0 => w::NewTerminal, 10 => w::NewGroup, 1 => w::CloseTerminal, 2 => w::RestartTerminal, 3 => w::PinTerminal, 4 => w::CommandHistory,
            5 => w::FindInTerminal, 6 => w::ToggleSidebar, 7 => w::ToggleInspector, 8 => w::OpenFolder);
        keys.push(KeyBinding::new(SHORTCUTS[9].1, w::OpenSettings, Some("Workspace")));
        cx.bind_keys(keys);
        cx.set_menus(vec![
            Menu::new("Terminal").items([
                MenuItem::action("Settings…", w::OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Hide Terminal", Hide),
                MenuItem::action("Quit Terminal", Quit),
            ]),
            Menu::new("Shell").items(shell),
            Menu::new("Edit").items([
                MenuItem::os_action("Copy", terminal::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", terminal::Paste, OsAction::Paste),
                MenuItem::os_action("Select All", terminal::SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action("Clear", terminal::Clear),
            ]),
            Menu::new("Window").items([MenuItem::action("Minimize", Minimize)]),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &Minimize, cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, _| window.minimize_window());
            }
        });

        // Nothing may outlive the app: a dev server left holding its port is exactly what
        // the process-group handling exists to prevent.
        let closing = store.clone();
        cx.on_app_quit(move |cx| {
            store::shutdown(&closing, cx);
            // The shells are gone, so this is the one moment a new version can take over.
            if let Err(error) = update::apply(&closing.read(cx).dir) {
                eprintln!("update not applied: {error}");
            }
            async {}
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let driven = std::env::var_os("GPUI_KIT_DRIVER").is_some();
        let bounds = Bounds::centered(None, size(px(1200.), px(780.)), cx);
        let mut options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), window_min_size: Some(size(px(720.), px(420.))), ..TitleBar::window_options() };
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.traffic_light_position = Some(point(px(14.), px(15.)));
        }
        gpui_kit::open_window(options, cx, move |window, cx| {
            let background = store.clone();
            window.on_window_should_close(cx, move |_, cx| {
                // The red button hides instead of quitting, so shells keep running; the
                // Dock icon brings the window back exactly as it was.
                if background.read(cx).settings.run_in_tray {
                    cx.hide();
                    false
                } else {
                    true
                }
            });
            cx.new(|cx| Workspace::new(store.clone(), window, cx))
        })
        .detach();
        // The driver runs in the background; taking focus there steals the user's keystrokes.
        if !driven {
            cx.activate(true);
        }
    });
}

