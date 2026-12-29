// The grid painter — run batching, background merging and the IME handler — is adapted from
// Zed (crates/terminal_view/src/terminal_element.rs), GPL-3.0-or-later, Copyright Zed
// Industries. Mouse reporting follows crates/terminal/src/mappings/mouse.rs from the same
// tree. Changes: reads alacritty's grid directly, with none of Zed's workspace types.

use crate::palette;
use crate::session::{SharedTerm, Size as GridSize};
use crate::store::{Store, StoreEvent};
use crate::ui::keys::to_esc_str;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::search::{Match, RegexSearch};
use alacritty_terminal::term::{TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use gpui::{
    App, Bounds, ClipboardItem, Context, Element, ElementId, Entity, FocusHandle, Focusable, Font, FontFeatures,
    FontStyle, FontWeight, GlobalElementId, Hsla, InputHandler, InspectorElementId, IntoElement, KeyDownEvent, LayoutId,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, ScrollDelta,
    ScrollEvent, SharedString, StrikethroughStyle, Style, Subscription, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, actions, div, fill, outline, point, prelude::*, px, relative, rgb, size,
};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

actions!(terminal, [Copy, Paste, SelectAll, Clear, ScrollPageUp, ScrollPageDown, ScrollTop, ScrollBottom]);

const LINE_HEIGHT: f32 = 1.2;
const PAD_X: f32 = 8.0;
const BLINK: Duration = Duration::from_millis(530);
pub const DEFAULT_MONO: &str = "Menlo";

/// Where the grid sits in the window, written at paint and read by the mouse handlers.
#[derive(Clone, Copy, Default)]
struct Layout {
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: usize,
    lines: usize,
}

pub struct TerminalView {
    store: Entity<Store>,
    pub id: i64,
    term: SharedTerm,
    dirty: Arc<AtomicBool>,
    focus: FocusHandle,
    layout: Rc<Cell<Layout>>,
    /// Text the input method is still composing; drawn over the cursor, not yet sent.
    marked: Option<String>,
    scroll_remainder: f32,
    /// The mouse button a full-screen program was told about, so the release goes there too.
    reported_button: Option<MouseButton>,
    cursor_on: bool,
    pub search: Option<Search>,
    _subscriptions: Vec<Subscription>,
}

pub struct Search {
    matches: Vec<Match>,
    pub current: usize,
}

impl Search {
    pub fn count(&self) -> usize {
        self.matches.len()
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn new(store: Entity<Store>, id: i64, window: &mut Window, cx: &mut Context<Self>) -> Option<Self> {
        let (term, dirty) = store.read(cx).session(id).map(|s| (s.term.clone(), s.dirty.clone()))?;
        let focus = cx.focus_handle();
        let subscriptions = vec![
            // Only the view showing a session repaints for it. A terminal nobody is looking
            // at never clears `dirty`, so its reader stops sending wakeups at all.
            cx.subscribe(&store, move |this: &mut Self, _, event, cx| {
                if matches!(event, StoreEvent::Wakeup(session) if *session == this.id) {
                    cx.notify();
                }
            }),
            cx.on_focus(&focus, window, |this, _, cx| this.focus_changed(true, cx)),
            cx.on_blur(&focus, window, |this, _, cx| this.focus_changed(false, cx)),
        ];
        // The blink only runs while this terminal has the keyboard, so an idle window in
        // the background repaints nothing.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let alive = this.update_in(cx, |this, window, cx| {
                    if this.focus.is_focused(window) && window.is_window_active() {
                        this.cursor_on = !this.cursor_on;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Some(Self {
            store,
            id,
            term,
            dirty,
            focus,
            layout: Default::default(),
            marked: None,
            scroll_remainder: 0.0,
            reported_button: None,
            cursor_on: true,
            search: None,
            _subscriptions: subscriptions,
        })
    }

    /// `None` when the session is already gone — it closed between the event and now.
    pub fn new_entity(store: Entity<Store>, id: i64, window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        store.read(cx).session(id)?;
        Some(cx.new(|cx| Self::new(store, id, window, cx).expect("session checked above")))
    }

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    fn write(&self, bytes: impl Into<Vec<u8>>, cx: &App) {
        if let Some(session) = self.store.read(cx).session(self.id) {
            session.write(bytes);
        }
    }

    /// Typing snaps the view back to the prompt and steadies the cursor.
    fn input(&mut self, bytes: impl Into<Vec<u8>>, cx: &mut Context<Self>) {
        {
            let mut term = self.term.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        self.cursor_on = true;
        self.write(bytes, cx);
        cx.notify();
    }

    /// Text put into the terminal by the app rather than typed — a history entry, a paste.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = if self.mode().contains(TermMode::BRACKETED_PASTE) {
            // The end marker inside the text would let a paste run itself as commands.
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };
        self.input(bytes, cx);
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.cursor_on = true;
        if self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.write(if focused { "\x1b[I" } else { "\x1b[O" }, cx);
        }
        cx.notify();
    }

    // ---- keyboard ----------------------------------------------------------------------

    pub fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Option is Meta, as it was under xterm: Alt-B/F move by word in every shell.
        if let Some(sequence) = to_esc_str(&event.keystroke, self.mode(), true) {
            self.marked = None;
            self.input(sequence.into_owned(), cx);
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.term.lock().selection_to_string().filter(|t| !t.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, cx);
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let (top, bottom, last) = (term.topmost_line(), term.bottommost_line(), term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, GridPoint::new(top, Column(0)), Side::Left);
        selection.update(GridPoint::new(bottom, last), Side::Right);
        term.selection = Some(selection);
        drop(term);
        cx.notify();
    }

    /// Cmd-K: drop the scrollback and let the shell redraw its prompt on a clean screen.
    fn clear(&mut self, _: &Clear, _: &mut Window, cx: &mut Context<Self>) {
        self.clear_screen(cx);
    }

    pub fn clear_screen(&mut self, cx: &mut Context<Self>) {
        {
            use alacritty_terminal::vte::ansi::{ClearMode, Handler};
            let mut term = self.term.lock();
            term.clear_screen(ClearMode::Saved);
            term.clear_screen(ClearMode::All);
            term.goto(0, 0);
        }
        self.input(vec![0x0c], cx);
    }

    fn scroll(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        self.term.lock().scroll_display(scroll);
        cx.notify();
    }

    // ---- mouse -------------------------------------------------------------------------

    /// The cell under a window position, in viewport rows, plus which half of it was hit.
    fn cell_at(&self, position: Point<Pixels>) -> (usize, usize, Side) {
        let l = self.layout.get();
        if l.cols == 0 || l.lines == 0 {
            return (0, 0, Side::Left);
        }
        let x = (position.x - l.origin.x).max(px(0.));
        let y = (position.y - l.origin.y).max(px(0.));
        let col = ((x / l.cell_width) as usize).min(l.cols - 1);
        let line = ((y / l.line_height) as usize).min(l.lines - 1);
        let side = if x % l.cell_width > l.cell_width / 2.0 { Side::Right } else { Side::Left };
        (line, col, side)
    }

    fn grid_point(&self, position: Point<Pixels>) -> (GridPoint, Side) {
        let (line, col, side) = self.cell_at(position);
        let offset = self.term.lock().grid().display_offset();
        (viewport_to_point(offset, GridPoint::new(line, Column(col))), side)
    }

    /// A program that asked for the mouse gets it — unless Shift is held, the usual way to
    /// say "this click is for the terminal, not for vim".
    fn reports_mouse(&self, modifiers: Modifiers) -> bool {
        !modifiers.shift && self.mode().intersects(TermMode::MOUSE_MODE)
    }

    fn report(&self, position: Point<Pixels>, button: u8, pressed: bool, modifiers: Modifiers, cx: &App) {
        let (line, col, _) = self.cell_at(position);
        if let Some(bytes) = mouse_report(line, col, button, pressed, modifiers, self.mode()) {
            self.write(bytes, cx);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.reports_mouse(event.modifiers) {
            self.reported_button = Some(event.button);
            self.report(event.position, button_code(event.button), true, event.modifiers, cx);
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let (point, side) = self.grid_point(event.position);
        let mut term = self.term.lock();
        if event.modifiers.shift && let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        } else {
            let kind = match event.click_count {
                0 | 1 => SelectionType::Simple,
                2 => SelectionType::Semantic,
                _ => SelectionType::Lines,
            };
            term.selection = Some(Selection::new(kind, point, side));
        }
        drop(term);
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mode = self.mode();
        if self.reports_mouse(event.modifiers) {
            let wanted = mode.contains(TermMode::MOUSE_MOTION) || (mode.contains(TermMode::MOUSE_DRAG) && event.pressed_button.is_some());
            if wanted {
                let code = event.pressed_button.map_or(35, |b| button_code(b) + 32);
                self.report(event.position, code, true, event.modifiers, cx);
            }
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (point, side) = self.grid_point(event.position);
        let l = self.layout.get();
        let mut term = self.term.lock();
        // Dragging past an edge pulls the scrollback along with it.
        if event.position.y < l.origin.y {
            term.scroll_display(Scroll::Delta(1));
        } else if event.position.y > l.origin.y + l.line_height * l.lines as f32 {
            term.scroll_display(Scroll::Delta(-1));
        }
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
        drop(term);
        cx.notify();
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.reported_button.take().is_some() {
            self.report(event.position, button_code(event.button), false, event.modifiers, cx);
            return;
        }
        let mut term = self.term.lock();
        if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
            term.selection = None;
        }
        drop(term);
        cx.notify();
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let l = self.layout.get();
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) if l.line_height > px(0.) => delta.y / l.line_height,
            ScrollDelta::Pixels(_) => 0.0,
        } + self.scroll_remainder;
        let whole = lines.trunc() as i32;
        self.scroll_remainder = lines - whole as f32;
        if whole == 0 {
            return;
        }
        let mode = self.mode();
        if self.reports_mouse(event.modifiers) {
            for _ in 0..whole.abs() {
                self.report(event.position, if whole > 0 { 64 } else { 65 }, true, event.modifiers, cx);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !event.modifiers.shift {
            // `less` and `man` have no scrollback of their own; the wheel becomes arrows.
            let arrow: &[u8] = if whole > 0 { b"\x1bOA" } else { b"\x1bOB" };
            self.write(arrow.repeat(whole.unsigned_abs() as usize), cx);
        } else {
            self.scroll(Scroll::Delta(whole), cx);
        }
    }

    // ---- find --------------------------------------------------------------------------

    /// Finds every match in the grid, scrollback included, and jumps to the one nearest
    /// the bottom — where the reader was looking.
    pub fn find(&mut self, query: &str, cx: &mut Context<Self>) {
        self.search = None;
        self.term.lock().selection = None;
        if !query.is_empty() && let Ok(mut regex) = RegexSearch::new(&escape_regex(query)) {
            let term = self.term.lock();
            let (start, end) = (GridPoint::new(term.topmost_line(), Column(0)), GridPoint::new(term.bottommost_line(), term.last_column()));
            let mut matches = Vec::new();
            let mut from = start;
            // shortcut: capped so a one-letter query over 10k lines cannot stall the UI.
            while matches.len() < 2000 && let Some(found) = term.regex_search_right(&mut regex, from, end) {
                let next = found.end().add(&*term, alacritty_terminal::index::Boundary::None, 1);
                if next <= *found.end() {
                    matches.push(found);
                    break;
                }
                from = next;
                matches.push(found);
            }
            drop(term);
            let current = matches.len().saturating_sub(1);
            self.search = Some(Search { matches, current });
            self.show_match(cx);
        }
        cx.notify();
    }

    pub fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(search) = self.search.as_mut().filter(|s| !s.matches.is_empty()) {
            let n = search.matches.len();
            search.current = if forward { (search.current + 1) % n } else { (search.current + n - 1) % n };
            self.show_match(cx);
        }
    }

    fn show_match(&mut self, cx: &mut Context<Self>) {
        if let Some(found) = self.search.as_ref().and_then(|s| s.matches.get(s.current)) {
            self.term.lock().scroll_to_point(*found.start());
        }
        cx.notify();
    }

    pub fn end_find(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        cx.notify();
    }
}

fn escape_regex(text: &str) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

fn button_code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        _ => 2,
    }
}

/// The bytes a program expects for a mouse event at a viewport cell.
fn mouse_report(line: usize, col: usize, button: u8, pressed: bool, modifiers: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let button = button + if modifiers.shift { 4 } else { 0 } + if modifiers.alt { 8 } else { 0 } + if modifiers.control { 16 } else { 0 };
    if mode.contains(TermMode::SGR_MOUSE) {
        return Some(format!("\x1b[<{button};{};{}{}", col + 1, line + 1, if pressed { 'M' } else { 'm' }).into_bytes());
    }
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    let limit = if utf8 { 2015 } else { 223 };
    if line >= limit || col >= limit {
        return None;
    }
    let mut out = vec![0x1b, b'[', b'M', 32 + if pressed { button } else { 3 + (button & !3) }];
    for position in [col, line] {
        let value = 33 + position;
        if utf8 && position >= 95 {
            out.extend([(0xC0 + value / 64) as u8, (0x80 + (value & 63)) as u8]);
        } else {
            out.push(value as u8);
        }
    }
    Some(out)
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &self.store.read(cx).settings;
        let family = settings.mono_font_family.trim();
        let element = TerminalElement {
            view: cx.entity(),
            store: self.store.clone(),
            id: self.id,
            term: self.term.clone(),
            dirty: self.dirty.clone(),
            focus: self.focus.clone(),
            layout: self.layout.clone(),
            font: Font {
                family: SharedString::from(if family.is_empty() { DEFAULT_MONO.to_string() } else { family.to_string() }),
                features: FontFeatures::disable_ligatures(),
                fallbacks: None,
                weight: FontWeight::MEDIUM,
                style: FontStyle::Normal,
            },
            font_size: px(settings.font_size.clamp(8.0, 40.0)),
            marked: self.marked.clone(),
            matches: self.search.as_ref().map(|s| (s.matches.clone(), s.current)),
            focused: self.focus.is_focused(window),
            cursor_on: self.cursor_on,
        };
        div()
            .size_full()
            .track_focus(&self.focus)
            .key_context("Terminal")
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(|this, _: &ScrollPageUp, _, cx| this.scroll(Scroll::PageUp, cx)))
            .on_action(cx.listener(|this, _: &ScrollPageDown, _, cx| this.scroll(Scroll::PageDown, cx)))
            .on_action(cx.listener(|this, _: &ScrollTop, _, cx| this.scroll(Scroll::Top, cx)))
            .on_action(cx.listener(|this, _: &ScrollBottom, _, cx| this.scroll(Scroll::Bottom, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .child(element)
    }
}

// ---- the element -------------------------------------------------------------------------

struct TerminalElement {
    view: Entity<TerminalView>,
    store: Entity<Store>,
    id: i64,
    term: SharedTerm,
    dirty: Arc<AtomicBool>,
    focus: FocusHandle,
    layout: Rc<Cell<Layout>>,
    font: Font,
    font_size: Pixels,
    marked: Option<String>,
    matches: Option<(Vec<Match>, usize)>,
    focused: bool,
    cursor_on: bool,
}

/// One stretch of same-coloured cells on one row.
struct Rect {
    line: usize,
    col: usize,
    cells: usize,
    color: Hsla,
}

/// One stretch of same-styled text on one row, shaped and painted as a single line.
struct Run {
    line: usize,
    col: usize,
    cells: usize,
    text: String,
    style: TextRun,
}

struct Cursor {
    line: usize,
    col: usize,
    wide: bool,
    shape: CursorShape,
    glyph: Option<char>,
}

pub struct Frame {
    layout: Layout,
    background: Hsla,
    rects: Vec<Rect>,
    runs: Vec<Run>,
    cursor: Option<Cursor>,
    cursor_color: Hsla,
}

fn hsla(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn resolve(color: Color, colors: &Colors) -> Hsla {
    let named = |n: NamedColor| {
        colors[n].map(|c| hsla((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32)).unwrap_or_else(|| match n as usize {
            i @ 0..=15 => hsla(palette::ANSI[i]),
            257 => hsla(palette::background()),
            // The dim colours: the plain ones, held back.
            i @ 259..=266 => hsla(palette::ANSI[i - 259]).opacity(0.7),
            268 => hsla(palette::foreground()).opacity(0.7),
            _ => hsla(palette::foreground()),
        })
    };
    match color {
        Color::Spec(c) => hsla((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32),
        Color::Named(n) => named(n),
        Color::Indexed(i) => colors[i as usize]
            .map(|c| hsla((c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32))
            .unwrap_or_else(|| hsla(palette::indexed(i))),
    }
}

impl TerminalElement {
    /// Reads the grid once, under the lock, into things that can be painted without it.
    /// Holding the lock through painting would make the reader thread wait on the GPU, and
    /// `cat` of a large file would stutter the whole window.
    fn snapshot(&self, layout: Layout) -> Frame {
        // Cleared *before* reading: output that lands while we paint must raise it again.
        self.dirty.store(false, Ordering::Release);
        let term = self.term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let background = hsla(palette::background());
        let selection_color = hsla(palette::selection());
        let in_match = |p: GridPoint| -> Option<bool> {
            let (matches, current) = self.matches.as_ref()?;
            matches.iter().enumerate().find(|(_, m)| m.contains(&p)).map(|(i, _)| i == *current)
        };

        let mut rects: Vec<Rect> = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        let mut under_cursor = None;

        for indexed in content.display_iter {
            let line = (indexed.point.line.0 + offset) as usize;
            let col = indexed.point.column.0;
            let cell = indexed.cell;
            let flags = cell.flags;
            if line >= layout.lines {
                continue;
            }
            if indexed.point == content.cursor.point {
                under_cursor = Some((cell.c, flags.contains(Flags::WIDE_CHAR)));
            }

            let (mut fg, mut bg) = (cell.fg, cell.bg);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let selected = content.selection.as_ref().is_some_and(|s: &SelectionRange| s.contains(indexed.point));
            let fill_color = match in_match(indexed.point) {
                Some(true) => Some(hsla(0xf5a524)),
                Some(false) => Some(hsla(0xf5a524).opacity(0.35)),
                None if selected => Some(selection_color),
                None if bg != Color::Named(NamedColor::Background) => Some(resolve(bg, content.colors)),
                None => None,
            };
            if let Some(color) = fill_color {
                match rects.last_mut() {
                    Some(last) if last.line == line && last.col + last.cells == col && last.color == color => last.cells += 1,
                    _ => rects.push(Rect { line, col, cells: 1, color }),
                }
            }

            // The second half of a wide character is a placeholder, not a glyph.
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN) {
                continue;
            }
            let c = if cell.c == '\t' { ' ' } else { cell.c };
            let decorated = flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
            if c == ' ' && !decorated && cell.zerowidth().is_none() {
                continue;
            }

            let mut color = resolve(fg, content.colors);
            if flags.contains(Flags::DIM) {
                color.a *= 0.7;
            }
            let style = TextRun {
                len: c.len_utf8(),
                font: Font {
                    weight: if flags.contains(Flags::BOLD) { FontWeight::BOLD } else { self.font.weight },
                    style: if flags.contains(Flags::ITALIC) { FontStyle::Italic } else { FontStyle::Normal },
                    ..self.font.clone()
                },
                color,
                background_color: None,
                underline: flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.),
                    wavy: flags.contains(Flags::UNDERCURL),
                }),
                strikethrough: flags.contains(Flags::STRIKEOUT).then(|| StrikethroughStyle { color: Some(color), thickness: px(1.) }),
            };
            let joins = runs.last().is_some_and(|last| {
                last.line == line
                    && last.col + last.cells == col
                    && last.style.font == style.font
                    && last.style.color == style.color
                    && last.style.underline == style.underline
                    && last.style.strikethrough == style.strikethrough
            });
            if !joins {
                runs.push(Run { line, col, cells: 0, text: String::new(), style: TextRun { len: 0, ..style } });
            }
            let run = runs.last_mut().unwrap();
            run.text.push(c);
            run.style.len += c.len_utf8();
            for &mark in cell.zerowidth().unwrap_or_default() {
                run.text.push(mark);
                run.style.len += mark.len_utf8();
            }
            // A wide glyph counts as one cell here on purpose: the cell after it then fails
            // the "adjacent" test above and starts a new run, back on the grid. Shaping
            // forces every glyph in a run to one cell's advance, which is only right for
            // the narrow ones.
            run.cells += 1;
        }

        let cursor_line = content.cursor.point.line.0 + offset;
        let cursor = (content.cursor.shape != CursorShape::Hidden && (0..layout.lines as i32).contains(&cursor_line)).then(|| {
            let (glyph, wide) = under_cursor.unwrap_or((' ', false));
            Cursor {
                line: cursor_line as usize,
                col: content.cursor.point.column.0,
                wide,
                shape: content.cursor.shape,
                glyph: (glyph != ' ').then_some(glyph),
            }
        });
        let cursor_color = resolve(Color::Named(NamedColor::Cursor), content.colors);
        Frame { layout, background, rects, runs, cursor, cursor_color }
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Frame {
        let text = window.text_system();
        let font_id = text.resolve_font(&self.font);
        // The cell is the font's own advance, never a guess: a rounded width drifts by a
        // pixel every few columns and box drawing stops lining up.
        let cell_width = text.em_advance(font_id, self.font_size).unwrap_or_else(|_| text.em_layout_width(font_id, self.font_size)).max(px(1.));
        // Rows snap to whole device pixels so glyphs do not shimmer between frames.
        let scale = window.scale_factor().max(1.);
        let line_height = px((f32::from(self.font_size) * LINE_HEIGHT * scale).round() / scale);

        let cols = (((bounds.size.width - px(PAD_X * 2.)) / cell_width).next_up().floor() as usize).max(2);
        let lines = ((bounds.size.height / line_height).next_up().floor() as usize).max(1);
        let layout = Layout { origin: point(bounds.origin.x + px(PAD_X), bounds.origin.y), cell_width, line_height, cols, lines };
        self.layout.set(layout);

        // The size the grid was fitted to has to reach the PTY, or `vim` draws for a window
        // that no longer exists.
        let size = GridSize { cols, lines };
        if self.store.read(cx).session(self.id).is_some_and(|s| s.size != size) {
            let (w, h) = (f32::from(cell_width) as u16, f32::from(line_height) as u16);
            self.store.update(cx, |store, _| {
                if let Some(session) = store.session_mut(self.id) {
                    session.resize(size, w, h);
                }
            });
        }
        self.snapshot(layout)
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), frame: &mut Frame, window: &mut Window, cx: &mut App) {
        let l = frame.layout;
        let at = |line: usize, col: usize| point(l.origin.x + l.cell_width * col as f32, l.origin.y + l.line_height * line as f32);
        let cells = |n: usize| size(l.cell_width * n as f32, l.line_height);

        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, frame.background));
            for rect in &frame.rects {
                // Widened to whole pixels so neighbouring rows of colour leave no seam.
                let origin = at(rect.line, rect.col);
                window.paint_quad(fill(Bounds::new(point(origin.x.floor(), origin.y), size((l.cell_width * rect.cells as f32).ceil(), l.line_height)), rect.color));
            }
            for run in &frame.runs {
                let shaped = window.text_system().shape_line(run.text.clone().into(), self.font_size, std::slice::from_ref(&run.style), Some(l.cell_width));
                let _ = shaped.paint(at(run.line, run.col), l.line_height, TextAlign::Left, None, window, cx);
            }

            let cursor_bounds = frame.cursor.as_ref().map(|c| Bounds::new(at(c.line, c.col), cells(if c.wide { 2 } else { 1 })));
            if let Some(marked) = self.marked.as_ref().filter(|m| !m.is_empty())
                && let Some(cursor) = cursor_bounds
            {
                // Composition in progress: the candidate text sits where the cursor is,
                // underlined, over whatever the grid has there.
                let color = hsla(palette::foreground());
                let run = TextRun {
                    len: marked.len(),
                    font: self.font.clone(),
                    color,
                    background_color: None,
                    underline: Some(UnderlineStyle { color: Some(color), thickness: px(1.), wavy: false }),
                    strikethrough: None,
                };
                let shaped = window.text_system().shape_line(marked.clone().into(), self.font_size, &[run], None);
                window.paint_quad(fill(Bounds::new(cursor.origin, size(shaped.width, l.line_height)), frame.background));
                let _ = shaped.paint(cursor.origin, l.line_height, TextAlign::Left, None, window, cx);
            } else if let (Some(cursor), Some(area)) = (&frame.cursor, cursor_bounds) {
                let color = frame.cursor_color;
                if !self.focused {
                    window.paint_quad(outline(area, color, gpui::BorderStyle::Solid));
                } else if self.cursor_on {
                    match cursor.shape {
                        CursorShape::Beam => window.paint_quad(fill(Bounds::new(area.origin, size(px(2.), l.line_height)), color)),
                        CursorShape::Underline => {
                            window.paint_quad(fill(Bounds::new(point(area.origin.x, area.origin.y + l.line_height - px(2.)), size(area.size.width, px(2.))), color))
                        }
                        CursorShape::HollowBlock => window.paint_quad(outline(area, color, gpui::BorderStyle::Solid)),
                        _ => {
                            window.paint_quad(fill(area, color));
                            if let Some(glyph) = cursor.glyph {
                                let run = TextRun { len: glyph.len_utf8(), font: self.font.clone(), color: frame.background, background_color: None, underline: None, strikethrough: None };
                                let shaped = window.text_system().shape_line(glyph.to_string().into(), self.font_size, &[run], None);
                                let _ = shaped.paint(area.origin, l.line_height, TextAlign::Left, None, window, cx);
                            }
                        }
                    }
                }
            }

            window.handle_input(&self.focus, TerminalInput { view: self.view.clone(), cursor: cursor_bounds }, cx);
        });
    }
}

/// Bridges the platform's text input — plain typing, dead keys, and input methods — to the
/// PTY. Anything `key_down` did not turn into an escape sequence arrives here as text.
struct TerminalInput {
    view: Entity<TerminalView>,
    cursor: Option<Bounds<Pixels>>,
}

impl InputHandler for TerminalInput {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.view.read(cx).marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App) -> Option<String> {
        None
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| {
            view.marked = None;
            view.input(text, cx);
        });
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| {
            view.marked = (!text.is_empty()).then(|| text.to_string());
            cx.notify();
        });
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| {
            view.marked = None;
            cx.notify();
        });
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        self.cursor
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }

    /// Holding a key must repeat it, not open the accent picker.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_and_legacy_mouse_reports() {
        let none = Modifiers::default();
        assert_eq!(mouse_report(0, 0, 0, true, none, TermMode::SGR_MOUSE).unwrap(), b"\x1b[<0;1;1M");
        assert_eq!(mouse_report(4, 9, 2, false, none, TermMode::SGR_MOUSE).unwrap(), b"\x1b[<2;10;5m");
        assert_eq!(mouse_report(1, 2, 64, true, Modifiers { shift: true, ..none }, TermMode::SGR_MOUSE).unwrap(), b"\x1b[<68;3;2M");
        // Legacy: release is button 3, coordinates are offset by 32 and 1-based.
        assert_eq!(mouse_report(0, 0, 0, true, none, TermMode::NONE).unwrap(), vec![0x1b, b'[', b'M', 32, 33, 33]);
        assert_eq!(mouse_report(0, 0, 0, false, none, TermMode::NONE).unwrap(), vec![0x1b, b'[', b'M', 35, 33, 33]);
        assert!(mouse_report(0, 300, 0, true, none, TermMode::NONE).is_none());
    }

    #[test]
    fn find_treats_the_query_as_literal_text() {
        assert_eq!(escape_regex("a.b(c)"), r"a\.b\(c\)");
        assert_eq!(escape_regex("plain text"), "plain text");
    }
}
