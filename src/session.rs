//! One live PTY and the grid it draws into.
//!
//! Three small threads per session, because each blocks on a different thing: one reads the
//! PTY, one writes to it, one waits for the shell to die. None of them touches the database
//! or the UI — they report over a channel and the main thread decides what it means.

use crate::hook::{self, HookEvent};
use crate::{ansi::strip_ansi, palette};
use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Processor, Rgb, StdSyncHandler};
use anyhow::Result;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use regex::Regex;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::Duration;

/// Raw output kept per session for `waitFor`. Small on purpose: the grid already holds
/// what the reader sees, this is only for a regex that wants the last few screens.
const TAIL_LIMIT: usize = 64 * 1024;
const SCROLLBACK_LINES: usize = 10_000;

pub enum Event {
    /// The grid changed. Sent once per burst — see `dirty`.
    Wakeup,
    Hook(HookEvent),
    Ports(Vec<u16>),
    Clipboard(String),
    Exit(i32),
}

pub type Sender = async_channel::Sender<(i64, Event)>;
pub type SharedTerm = Arc<FairMutex<Term<Listener>>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Size {
    pub cols: usize,
    pub lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// What the terminal emulator wants from the outside world.
#[derive(Clone)]
pub struct Listener {
    id: i64,
    events: Sender,
    input: mpsc::Sender<Vec<u8>>,
    window: Arc<Mutex<WindowSize>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        match event {
            // Answers to the program's own questions (cursor position, device attributes)
            // go back down the PTY, or `vim` waits for a reply that never comes.
            TermEvent::PtyWrite(text) => drop(self.input.send(text.into_bytes())),
            TermEvent::ColorRequest(index, format) => {
                let rgb = match index {
                    0..=255 => palette::indexed(index as u8),
                    257 => palette::background(),
                    _ => palette::foreground(),
                };
                let rgb = Rgb { r: (rgb >> 16) as u8, g: (rgb >> 8) as u8, b: rgb as u8 };
                drop(self.input.send(format(rgb).into_bytes()));
            }
            TermEvent::TextAreaSizeRequest(format) => {
                let size = *self.window.lock().unwrap();
                drop(self.input.send(format(size).into_bytes()));
            }
            TermEvent::ClipboardStore(_, text) => drop(self.events.send_blocking((self.id, Event::Clipboard(text)))),
            _ => {}
        }
    }
}

pub struct Session {
    /// Also the row id in the `tab` log.
    pub id: i64,
    pub project_id: Option<i64>,
    pub group_id: i64,
    pub title: String,
    /// A title the reader typed. `cd` must not overwrite it.
    pub title_pinned: bool,
    pub cwd: String,
    pub shell: String,
    pub term: SharedTerm,
    /// The shell's real exit status, from `wait()`. None while it runs.
    pub exit_code: Option<i32>,
    pub pending: Option<crate::history::Pending>,
    /// Set by the reader when it changes the grid, cleared by whoever repaints. The reader
    /// only sends `Wakeup` on the false→true edge, so `cat` of a huge file costs one event
    /// per frame instead of one per read.
    pub dirty: Arc<AtomicBool>,
    pub size: Size,
    tail: Arc<Mutex<VecDeque<u8>>>,
    input: mpsc::Sender<Vec<u8>>,
    window: Arc<Mutex<WindowSize>>,
    master: Option<Box<dyn MasterPty + Send>>,
    pub pid: Option<i32>,
    exited: Arc<AtomicBool>,
}

pub struct Spawn<'a> {
    pub id: i64,
    pub project_id: Option<i64>,
    pub group_id: i64,
    pub title: String,
    pub cwd: &'a str,
    pub shell: &'a str,
    pub store: &'a Path,
    pub events: Sender,
}

pub fn default_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into())
}

/// What a tab is called: what the reader typed, else the folder it sits in. One rule in one
/// place, because it is asked when the tab opens, when the shell `cd`s, and when the title
/// is edited — and a rename that disagreed with the fallback would show up as a tab whose
/// title depends on which of the three happened last.
pub fn title_for(cwd: &str, typed: &str) -> String {
    let typed: String = typed.trim().chars().take(80).collect();
    if !typed.is_empty() {
        return typed;
    }
    match crate::paths::basename(cwd) {
        "" => "terminal".into(),
        name => name.into(),
    }
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    // These threads hold a read buffer and a parser, not a call tree.
    let _ = std::thread::Builder::new().name(name.into()).stack_size(256 * 1024).spawn(f);
}

impl Session {
    pub fn spawn(o: Spawn) -> Result<Session> {
        let size = Size { cols: 80, lines: 24 };
        let pair = native_pty_system().openpty(PtySize { rows: size.lines as u16, cols: size.cols as u16, pixel_width: 0, pixel_height: 0 })?;

        // `-l`: a login shell, so PATH is the user's even when the app was started from
        // Finder with launchd's bare environment.
        let mut cmd = CommandBuilder::new(o.shell);
        cmd.arg("-l");
        cmd.cwd(if Path::new(o.cwd).is_dir() { o.cwd.to_string() } else { crate::paths::home().to_string_lossy().into_owned() });
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "terminal-rs");
        for (key, value) in hook::env(o.store) {
            cmd.env(key, value);
        }

        // portable-pty does `setsid()` *and* `TIOCSCTTY` before exec, so the shell owns the
        // terminal. Without the second, zsh turns job control on and every `tcsetpgrp` it
        // makes is a no-op: `^C` echoes, `sleep 30` keeps sleeping. Guarded by tests/pty.rs.
        let mut child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let pid = child.process_id().map(|p| p as i32);
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;

        let (input, input_rx) = mpsc::channel::<Vec<u8>>();
        let window = Arc::new(Mutex::new(WindowSize { num_lines: 24, num_cols: 80, cell_width: 8, cell_height: 16 }));
        let listener = Listener { id: o.id, events: o.events.clone(), input: input.clone(), window: window.clone() };
        let term = Arc::new(FairMutex::new(Term::new(Config { scrolling_history: SCROLLBACK_LINES, ..Config::default() }, &size, listener)));
        let dirty = Arc::new(AtomicBool::new(false));
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new(AtomicBool::new(false));
        let id = o.id;

        // Writes are queued, never made from the main thread: a paste into a program that
        // is not reading fills the tty's input queue, and a blocking write would freeze
        // the whole window with it.
        thread("pty-write", move || {
            while let Ok(bytes) = input_rx.recv() {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        });

        thread("pty-read", {
            let (term, dirty, tail, events) = (term.clone(), dirty.clone(), tail.clone(), o.events.clone());
            move || {
                let mut buf = vec![0u8; 64 * 1024];
                let mut carry = Vec::new();
                let mut hooks = Vec::new();
                // shortcut: a synchronized update (CSI ?2026h) that is never closed is only
                // released by the next read, not by a timer. Upgrade to a timed read if a
                // program is seen to hang mid-frame.
                let mut parser: Processor<StdSyncHandler> = Processor::new();
                loop {
                    let n = match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    let clean = hook::strip(&buf[..n], &mut carry, &mut hooks);
                    for event in hooks.drain(..) {
                        let _ = events.send_blocking((id, Event::Hook(event)));
                    }
                    if clean.is_empty() {
                        continue;
                    }
                    {
                        let mut tail = tail.lock().unwrap();
                        tail.extend(&clean);
                        let over = tail.len().saturating_sub(TAIL_LIMIT);
                        tail.drain(..over);
                    }
                    let ports = find_ports(&clean);
                    if !ports.is_empty() {
                        let _ = events.send_blocking((id, Event::Ports(ports)));
                    }
                    parser.advance(&mut *term.lock(), &clean);
                    if !dirty.swap(true, Ordering::AcqRel) {
                        let _ = events.send_blocking((id, Event::Wakeup));
                    }
                }
            }
        });

        // The exit code comes from `wait()`, never from the PTY closing: EOF on the master
        // says the terminal went away, not how the shell ended.
        thread("pty-wait", {
            let (events, exited) = (o.events, exited.clone());
            move || {
                let code = child.wait().map(|status| status.exit_code() as i32).unwrap_or(-1);
                exited.store(true, Ordering::Release);
                let _ = events.send_blocking((id, Event::Exit(code)));
            }
        });

        Ok(Session {
            id,
            project_id: o.project_id,
            group_id: o.group_id,
            title: o.title,
            title_pinned: false,
            cwd: o.cwd.to_string(),
            shell: o.shell.to_string(),
            term,
            exit_code: None,
            pending: None,
            dirty,
            size,
            tail,
            input,
            window,
            master: Some(pair.master),
            pid,
            exited,
        })
    }

    pub fn running(&self) -> bool {
        self.exit_code.is_none()
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        if self.running() {
            let _ = self.input.send(bytes.into());
        }
    }

    /// The grid and the PTY are resized **together**. Do one without the other and `vim`
    /// draws for a size the window no longer has.
    pub fn resize(&mut self, size: Size, cell_width: u16, cell_height: u16) {
        if size == self.size || size.cols == 0 || size.lines == 0 {
            return;
        }
        self.size = size;
        *self.window.lock().unwrap() =
            WindowSize { num_lines: size.lines as u16, num_cols: size.cols as u16, cell_width, cell_height };
        self.term.lock().resize(size);
        if let Some(master) = &self.master {
            let _ = master.resize(PtySize {
                rows: size.lines as u16,
                cols: size.cols as u16,
                pixel_width: size.cols as u16 * cell_width,
                pixel_height: size.lines as u16 * cell_height,
            });
        }
    }

    /// SIGINT goes through the terminal: the tty driver delivers it to the *foreground* job,
    /// so Ctrl-C stops `sleep` and leaves the shell at its prompt.
    pub fn interrupt(&self) {
        self.write(vec![0x03]);
    }

    /// Everything else goes to the whole process group. `bun run dev` is a child of the
    /// shell; signalling the shell alone leaves Vite holding the port after Stop says it
    /// stopped. The shell is a session leader, so its pid doubles as its group.
    pub fn kill(&self, signal: i32) {
        if let Some(pid) = self.pid.filter(|_| !self.exited.load(Ordering::Acquire)) {
            kill_group(pid, signal);
        }
    }

    /// SIGHUP, then SIGKILL if it is still there three seconds later. SIGHUP rather than
    /// SIGTERM: an interactive shell with job control ignores SIGTERM, while SIGHUP is what
    /// a real terminal sends when its window goes away — the shell answers in milliseconds
    /// and hangs up its own jobs on the way out.
    pub fn close(&mut self) {
        self.master = None;
        let (Some(pid), exited) = (self.pid.take(), self.exited.clone()) else { return };
        if exited.load(Ordering::Acquire) {
            return;
        }
        kill_group(pid, libc::SIGHUP);
        thread("pty-reap", move || {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                if exited.load(Ordering::Acquire) {
                    return;
                }
            }
            kill_group(pid, libc::SIGKILL);
        });
    }

    /// For quitting: nothing may outlive the app, so this one waits.
    pub fn close_now(&mut self) {
        self.master = None;
        let Some(pid) = self.pid.take() else { return };
        if self.exited.load(Ordering::Acquire) {
            return;
        }
        kill_group(pid, libc::SIGHUP);
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(50));
            if self.exited.load(Ordering::Acquire) {
                return;
            }
        }
        kill_group(pid, libc::SIGKILL);
    }

    /// Whether the recent output, escapes removed, matches a preset's `waitFor`.
    pub fn output_matches(&self, pattern: &Regex) -> bool {
        let tail = self.tail.lock().unwrap();
        let (a, b) = tail.as_slices();
        tail_matches(&[a, b].concat(), pattern)
    }
}

pub fn tail_matches(raw: &[u8], pattern: &Regex) -> bool {
    pattern.is_match(&strip_ansi(&String::from_utf8_lossy(raw)))
}

fn kill_group(pid: i32, signal: i32) {
    // SAFETY: plain syscalls on a pid we spawned; a stale pid yields ESRCH, which is the
    // answer we want.
    unsafe {
        if libc::kill(-pid, signal) != 0 {
            // Group already gone; fall back to the shell so the intent still lands.
            libc::kill(pid, signal);
        }
    }
}

static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:localhost|127\.0\.0\.1|0\.0\.0\.0):(\d{2,5})").unwrap());

/// Ports are harvested from what the dev servers print, not from scanning the system: a
/// port a project never mentioned is not this project's port. Matched against *stripped*
/// output — Vite prints the port in colour, so the raw stream reads `localhost:\x1b[36m2079`.
pub fn find_ports(raw: &[u8]) -> Vec<u16> {
    // Nearly every read has no port in it; do not pay for two regexes to learn that.
    if memchr::memmem::find(raw, b"localhost:").is_none() && memchr::memmem::find(raw, b".0.0.").is_none() {
        return Vec::new();
    }
    PORT.captures_iter(&strip_ansi(&String::from_utf8_lossy(raw)))
        .filter_map(|cap| cap[1].parse::<u16>().ok())
        .filter(|port| *port >= 80)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_is_typed_name_else_folder() {
        assert_eq!(title_for("/Users/me/project/api", ""), "api");
        assert_eq!(title_for("/Users/me/project/api/", "  "), "api");
        assert_eq!(title_for("/Users/me/project/api", "  backend "), "backend");
        assert_eq!(title_for("/", ""), "terminal");
        assert_eq!(title_for("/x", &"a".repeat(200)).chars().count(), 80);
    }

    #[test]
    fn ports_come_from_coloured_output() {
        assert_eq!(find_ports("  ➜  Local:   http://localhost:\x1b[36m2079\x1b[39m/".as_bytes()), vec![2079]);
        assert_eq!(find_ports(b"0.0.0.0:80 127.0.0.1:65535 localhost:7 localhost:99999"), vec![80, 65535]);
        assert!(find_ports(b"12:30:45 compiled in 3s").is_empty());
    }

    #[test]
    fn wait_for_reads_stripped_output() {
        let re = Regex::new("Server listening").unwrap();
        assert!(tail_matches(b"\x1b[32mServer\x1b[0m listening on 3000", &re));
        assert!(!tail_matches(b"starting...", &re));
    }

    // ---- against a real shell ---------------------------------------------------------
    //
    // These are the failures that arrive without an error message: a shell that does not
    // own its terminal still echoes `^C`, it just never interrupts anything.

    struct Live {
        session: Session,
        rx: async_channel::Receiver<(i64, Event)>,
    }

    impl Live {
        fn start(name: &str) -> Live {
            let store = std::env::temp_dir().join(format!("terminal-rs-pty-{name}-{}", std::process::id()));
            hook::install(&store).unwrap();
            let (tx, rx) = async_channel::unbounded();
            let session = Session::spawn(Spawn {
                id: 1,
                project_id: None,
                group_id: 0,
                title: "t".into(),
                cwd: "/tmp",
                shell: "/bin/zsh",
                store: &store,
                events: tx,
            })
            .unwrap();
            let mut live = Live { session, rx };
            // The first prompt: `precmd` has run, so the shell is reading.
            live.until(10, "first prompt", |e| matches!(e, Event::Hook(HookEvent::Cwd(_))));
            live
        }

        fn until(&mut self, seconds: u64, what: &str, mut found: impl FnMut(&Event) -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
            while std::time::Instant::now() < deadline {
                match self.rx.try_recv() {
                    Ok((_, event)) if found(&event) => return,
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
            panic!("timed out waiting for {what}");
        }

        fn run(&mut self, command: &str) {
            self.session.write(format!("{command}\r"));
        }
    }

    #[test]
    fn ctrl_c_stops_the_foreground_job_and_leaves_the_shell() {
        let mut live = Live::start("ctrlc");
        live.run("sleep 30");
        live.until(5, "preexec", |e| matches!(e, Event::Hook(HookEvent::Cmd(c)) if c == "sleep 30"));
        std::thread::sleep(Duration::from_millis(300));
        let started = std::time::Instant::now();
        live.session.interrupt();
        live.until(5, "exit 130", |e| matches!(e, Event::Hook(HookEvent::Exit(130))));
        assert!(started.elapsed() < Duration::from_secs(3));

        // Still a shell: it takes another command and reports its real status.
        live.run("exit 7");
        live.until(5, "shell exit code", |e| matches!(e, Event::Exit(7)));
    }

    #[test]
    fn resize_reaches_the_tty_and_cd_is_reported() {
        let mut live = Live::start("resize");
        live.session.resize(Size { cols: 101, lines: 31 }, 8, 16);
        live.run("stty size");
        live.until(5, "stty exit", |e| matches!(e, Event::Hook(HookEvent::Exit(0))));
        assert!(live.session.output_matches(&Regex::new(r"31 101").unwrap()));
        assert_eq!(live.session.term.lock().columns(), 101);

        live.run("cd /usr; true");
        live.until(5, "cwd after cd", |e| matches!(e, Event::Hook(HookEvent::Cwd(p)) if p == "/usr"));
        live.session.close_now();
    }

    #[test]
    fn close_takes_the_whole_process_group() {
        let mut live = Live::start("group");
        live.run("sleep 300 & sleep 301");
        live.until(5, "preexec", |e| matches!(e, Event::Hook(HookEvent::Cmd(_))));
        std::thread::sleep(Duration::from_millis(300));
        let pid = live.session.pid.unwrap();
        // `pgrep -s` does not exist on macOS, so collect the jobs while their parent is still alive.
        let out = std::process::Command::new("pgrep").args(["-P", &pid.to_string()]).output().unwrap();
        let jobs: Vec<i32> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect();
        assert_eq!(jobs.len(), 2, "expected both sleeps under the shell: {jobs:?}");
        live.session.close();
        live.until(5, "shell gone", |e| matches!(e, Event::Exit(_)));
        std::thread::sleep(Duration::from_millis(300));
        for job in jobs {
            assert_ne!(unsafe { libc::kill(job, 0) }, 0, "job {job} survived the close");
        }
    }
}
