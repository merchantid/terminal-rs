//! Terminal colours, as plain numbers so the PTY side can answer colour queries without
//! knowing anything about the UI.

use std::sync::atomic::{AtomicBool, Ordering};

/// The sixteen ANSI colours are fixed, on purpose. Background and foreground follow the
/// app's theme, but red has to stay red when the chrome is re-skinned: these carry meaning
/// that belongs to the program writing them. Lifted slightly from the xterm set so they
/// hold contrast on a light background too.
pub const ANSI: [u32; 16] = [
    0x3b4252, 0xbf4040, 0x3d8a4e, 0xa37b1a, 0x3b6ea8, 0x8d5aa8, 0x2c7f8c, 0xc8ccd4, //
    0x6c7486, 0xe05252, 0x54b96b, 0xd1a02c, 0x5a8ecb, 0xb07cc9, 0x45a3b2, 0xf0f2f5,
];

static DARK: AtomicBool = AtomicBool::new(true);

pub fn set_dark(dark: bool) {
    DARK.store(dark, Ordering::Relaxed);
}

pub fn is_dark() -> bool {
    DARK.load(Ordering::Relaxed)
}

pub fn background() -> u32 {
    if is_dark() { 0x0a0a0a } else { 0xffffff }
}

pub fn foreground() -> u32 {
    if is_dark() { 0xededed } else { 0x202020 }
}

pub fn selection() -> u32 {
    if is_dark() { 0x26355c } else { 0xd6e2fb }
}

/// xterm's 256-colour table: 16 ANSI, a 6×6×6 cube, 24 greys.
pub fn indexed(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let i = i as u32 - 16;
            let level = |n: u32| if n == 0 { 0 } else { n * 40 + 55 };
            level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
        }
        _ => {
            let v = (i as u32 - 232) * 10 + 8;
            v << 16 | v << 8 | v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_matches_xterm() {
        assert_eq!(indexed(1), ANSI[1]);
        assert_eq!(indexed(16), 0x000000);
        assert_eq!(indexed(196), 0xff0000);
        assert_eq!(indexed(231), 0xffffff);
        assert_eq!(indexed(232), 0x080808);
        assert_eq!(indexed(255), 0xeeeeee);
    }
}
