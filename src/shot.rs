//! Dev-only self-portrait. `TERMINAL_RS_SHOT=out.png` renders the window to a PNG and quits;
//! `TERMINAL_RS_TYPE` is sent to the active terminal first (`\r` and `\e` are unescaped),
//! and `TERMINAL_RS_WAIT` is how many milliseconds to let it settle.

use crate::store::Store;
use gpui::{App, Entity, Window};
use std::time::Duration;

pub fn arm(store: Entity<Store>, window: &mut Window, cx: &mut App) {
    let Ok(path) = std::env::var("TERMINAL_RS_SHOT") else { return };
    let typed = std::env::var("TERMINAL_RS_TYPE").unwrap_or_default().replace("\\r", "\r").replace("\\e", "\x1b");
    let wait = std::env::var("TERMINAL_RS_WAIT").ok().and_then(|w| w.parse().ok()).unwrap_or(1500);
    window
        .spawn(cx, async move |cx| {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let _ = store.update(cx, |store, _| {
                if let Some(session) = store.active_session() {
                    session.write(typed);
                }
            });
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            let _ = cx.update(|window, cx| {
                // A hidden window is never asked for a frame, so draw one by hand.
                window.refresh();
                let _ = window.draw(cx);
                match window.render_to_image() {
                    Ok(image) => println!("shot {path}: {:?}", image.save(&path)),
                    Err(error) => println!("shot failed: {error}"),
                }
                cx.quit();
            });
        })
        .detach();
}
