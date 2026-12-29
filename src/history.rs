use crate::paths::now_ms;
use crate::settings::Settings;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value};
use std::collections::HashMap;
use std::sync::LazyLock;

static NOISE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*$|^(ls|cd|clear|exit|pwd)\s*$").unwrap());

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub id: i64,
    pub project_id: Option<i64>,
    pub text: String,
    pub cwd: Option<String>,
    pub run_count: i64,
    pub fail_count: i64,
    pub last_run_at: i64,
    pub pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HistorySort {
    #[default]
    Frecency,
    Count,
    Recent,
    Pinned,
}

/// The command a session is in the middle of, so `Exit=` can be attributed.
#[derive(Clone, Debug)]
pub struct Pending {
    pub id: i64,
    pub text: String,
    pub started_at: i64,
}

/// What `Exit=` closed off: the text, how it ended, and how long it took.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub text: String,
    pub code: i32,
    pub ms: i64,
}

pub fn record_command(conn: &Connection, project_id: Option<i64>, cwd: &str, command: &str) -> Option<Pending> {
    let text = command.trim();
    if NOISE.is_match(text) {
        return None;
    }
    let now = now_ms();
    let id = conn
        .query_row(
            "INSERT INTO command (project_id, text, cwd, run_count, last_run_at, first_run_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?4)
             ON CONFLICT(project_key, text) DO UPDATE SET
               run_count = run_count + 1, last_run_at = excluded.last_run_at, cwd = excluded.cwd
             RETURNING id",
            params![project_id, text, cwd, now],
            |r| r.get(0),
        )
        .ok()?;
    Some(Pending { id, text: text.to_string(), started_at: now })
}

/// Closes off the command `record_command` opened.
///
/// The pending entry is **taken**, not read. `precmd` runs on every prompt, including the
/// one after a bare Enter — and on that one no command ran, so `$?` still holds the previous
/// status. Leaving the entry in place would count that failure again for every empty line.
pub fn record_exit(conn: &Connection, pending: &mut Option<Pending>, code: i32) -> Option<Finished> {
    let entry = pending.take()?;
    if code != 0 {
        let _ = conn.execute("UPDATE command SET fail_count = fail_count + 1 WHERE id = ?1", [entry.id]);
    }
    Some(Finished { text: entry.text, code, ms: now_ms() - entry.started_at })
}

/// A failure is always worth interrupting for, however fast. A success only once it took
/// long enough that you plausibly stopped watching.
pub fn should_notify(done: &Finished, settings: &Settings) -> bool {
    settings.notify_enabled && (done.code != 0 || done.ms >= settings.notify_after_ms)
}

pub fn format_duration(ms: i64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let seconds = (ms as f64 / 1000.0).round() as i64;
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m {s}s"),
    }
}

// ---- seeding from the user's existing history ------------------------------------------

/// zsh stores bytes it considers special "metafied": `0x83` followed by the byte XOR 32.
/// Undoing that is what makes non-ASCII commands readable instead of mojibake.
fn unmetafy(raw: &[u8]) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied();
    while let Some(b) = bytes.next() {
        out.push(if b == 0x83 { bytes.next().map_or(b, |n| n ^ 0x20) } else { b });
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_zsh_history(raw: &[u8]) -> HashMap<String, i64> {
    let text = unmetafy(raw);
    let mut counts = HashMap::new();
    // A multi-line command is stored as several lines each ending in `\`. Split on those
    // and every continuation is filed as a command of its own — which is how a bare `\`
    // ends up as the second most used command in the list.
    let mut buffer = String::new();
    for line in text.split('\n') {
        // `: <epoch>:<elapsed>;<command>` when EXTENDED_HISTORY is on, else the bare command.
        let body = match line.strip_prefix(": ").and_then(|rest| rest.split_once(';')) {
            Some((stamp, cmd)) if stamp.split(':').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) => cmd,
            _ => line,
        };
        if let Some(head) = body.strip_suffix('\\') {
            buffer.push_str(head);
            buffer.push('\n');
            continue;
        }
        buffer.push_str(body);
        let command = buffer.trim();
        if !NOISE.is_match(command) {
            *counts.entry(command.to_string()).or_insert(0) += 1;
        }
        buffer.clear();
    }
    counts
}

/// Runs once. `~/.zsh_history` already holds thousands of lines, so "most used" is useful
/// on first launch instead of after a fortnight. It is a seed, not a source of truth: no
/// per-project attribution, and no real timestamps unless EXTENDED_HISTORY is on.
pub fn seed_from_zsh_history(conn: &mut Connection) {
    if crate::db::get_setting(conn, "history_seeded").is_some() {
        return;
    }
    crate::db::set_setting(conn, "history_seeded", "1");
    let file = std::env::var_os("HISTFILE").map(Into::into).unwrap_or_else(|| crate::paths::home().join(".zsh_history"));
    let Ok(raw) = std::fs::read(file) else { return };
    let now = now_ms();
    let Ok(tx) = conn.transaction() else { return };
    for (text, count) in parse_zsh_history(&raw) {
        let _ = tx.execute(
            "INSERT INTO command (project_id, text, cwd, run_count, last_run_at, first_run_at)
             VALUES (NULL, ?1, NULL, ?2, ?3, ?3)
             ON CONFLICT(project_key, text) DO UPDATE SET run_count = run_count + excluded.run_count",
            params![text, count, now],
        );
    }
    let _ = tx.commit();
}

// ---- reading -----------------------------------------------------------------------------

#[derive(Default, Clone, Debug)]
pub struct HistoryQuery {
    pub project_id: Option<i64>,
    /// Commands run in this folder. A command row is shared by every run of that text, so
    /// it cannot belong to one terminal; scoping by folder is the honest "per terminal".
    pub cwd: Option<String>,
    pub sort: HistorySort,
    pub q: String,
    pub limit: i64,
}

/// The statement and its parameters, built apart from the database so the one thing that
/// goes wrong here — parameters bound in the wrong order — can be tested.
pub fn history_query(o: &HistoryQuery) -> (String, Vec<Value>) {
    let mut wheres: Vec<&str> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(id) = o.project_id {
        wheres.push("(project_id = ? OR project_id IS NULL)");
        params.push(id.into());
    }
    if let Some(cwd) = o.cwd.as_ref().filter(|c| !c.is_empty()) {
        wheres.push("cwd = ?");
        params.push(cwd.clone().into());
    }
    if !o.q.is_empty() {
        wheres.push("text LIKE ?");
        params.push(format!("%{}%", o.q).into());
    }
    if o.sort == HistorySort::Pinned {
        wheres.push("pinned = 1");
    }
    let order = match o.sort {
        // Often *and* recently: count divided by age in days. 50 runs last month should
        // lose to 5 runs yesterday.
        // shortcut: naive decay, swap for a windowed exponential if the ordering feels wrong.
        HistorySort::Frecency => "run_count * 1.0 / (1 + (? - last_run_at) / 86400000.0) DESC",
        HistorySort::Count => "run_count DESC, last_run_at DESC",
        HistorySort::Recent => "last_run_at DESC",
        HistorySort::Pinned => "pinned DESC, run_count DESC",
    };
    // After the WHERE parameters, never before: SQLite binds `?` in statement order, and
    // frecency's clock sits in the ORDER BY. Bound first, a search compares the command
    // text against a timestamp and every filtered query comes back empty.
    if o.sort == HistorySort::Frecency {
        params.push(now_ms().into());
    }
    params.push(if o.limit > 0 { o.limit } else { 200 }.into());
    let where_sql = if wheres.is_empty() { String::new() } else { format!("WHERE {}", wheres.join(" AND ")) };
    (
        format!(
            "SELECT id, project_id, text, cwd, run_count, fail_count, last_run_at, pinned FROM command {where_sql} ORDER BY {order} LIMIT ?"
        ),
        params,
    )
}

pub fn list_history(conn: &Connection, o: &HistoryQuery) -> Vec<HistoryEntry> {
    let (sql, params) = history_query(o);
    let Ok(mut stmt) = conn.prepare_cached(&sql) else { return Vec::new() };
    stmt.query_map(params_from_iter(params), |r| {
        Ok(HistoryEntry {
            id: r.get(0)?,
            project_id: r.get(1)?,
            text: r.get(2)?,
            cwd: r.get(3)?,
            run_count: r.get(4)?,
            fail_count: r.get(5)?,
            last_run_at: r.get(6)?,
            pinned: r.get::<_, i64>(7)? != 0,
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

pub fn set_pinned(conn: &Connection, id: i64, pinned: bool) {
    let _ = conn.execute("UPDATE command SET pinned = ?1 WHERE id = ?2", params![pinned, id]);
}

pub fn delete_command(conn: &Connection, id: i64) {
    let _ = conn.execute("DELETE FROM command WHERE id = ?1", [id]);
}

#[allow(dead_code)]
pub fn command_text(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row("SELECT text FROM command WHERE id = ?1", [id], |r| r.get(0)).optional().ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_memory;

    fn q(sort: HistorySort) -> HistoryQuery {
        HistoryQuery { sort, ..Default::default() }
    }

    #[test]
    fn ungrouped_commands_count_up_instead_of_duplicating() {
        let conn = open_memory();
        for _ in 0..3 {
            record_command(&conn, None, "/tmp", "bun run dev").unwrap();
        }
        let rows = list_history(&conn, &q(HistorySort::Count));
        assert_eq!(rows.len(), 1, "NULL project must still be unique");
        assert_eq!(rows[0].run_count, 3);
    }

    #[test]
    fn same_text_is_separate_per_project() {
        let conn = open_memory();
        conn.execute("INSERT INTO project (id, name, created_at) VALUES (1, 'p', 0)", []).unwrap();
        record_command(&conn, None, "/a", "make").unwrap();
        record_command(&conn, Some(1), "/b", "make").unwrap();
        assert_eq!(list_history(&conn, &q(HistorySort::Recent)).len(), 2);
    }

    #[test]
    fn noise_is_not_recorded() {
        let conn = open_memory();
        for text in ["", "  ", "ls", "cd", "clear ", "pwd"] {
            assert!(record_command(&conn, None, "/", text).is_none(), "{text:?}");
        }
        assert!(record_command(&conn, None, "/", "ls -la").is_some());
    }

    #[test]
    fn exit_is_consumed_so_a_bare_enter_does_not_fail_twice() {
        let conn = open_memory();
        let mut pending = record_command(&conn, None, "/", "false");
        let done = record_exit(&conn, &mut pending, 1).unwrap();
        assert_eq!((done.text.as_str(), done.code), ("false", 1));
        assert!(record_exit(&conn, &mut pending, 1).is_none());
        assert_eq!(list_history(&conn, &q(HistorySort::Recent))[0].fail_count, 1);
    }

    #[test]
    fn filters_bind_in_statement_order_for_every_sort() {
        let conn = open_memory();
        record_command(&conn, None, "/x", "cargo test").unwrap();
        record_command(&conn, None, "/y", "cargo build").unwrap();
        for sort in [HistorySort::Frecency, HistorySort::Count, HistorySort::Recent] {
            let rows = list_history(&conn, &HistoryQuery { sort, q: "test".into(), cwd: Some("/x".into()), ..Default::default() });
            assert_eq!(rows.len(), 1, "{sort:?}");
            assert_eq!(rows[0].text, "cargo test");
        }
        set_pinned(&conn, 1, true);
        assert_eq!(list_history(&conn, &q(HistorySort::Pinned)).len(), 1);
    }

    #[test]
    fn notify_rule() {
        let s = Settings::default();
        let done = |code, ms| Finished { text: "x".into(), code, ms };
        assert!(should_notify(&done(1, 5), &s));
        assert!(!should_notify(&done(0, 5), &s));
        assert!(should_notify(&done(0, 10_000), &s));
        assert!(!should_notify(&done(1, 99_999), &Settings { notify_enabled: false, ..s }));
        assert_eq!(format_duration(950), "950ms");
        assert_eq!(format_duration(61_000), "1m 1s");
        assert_eq!(format_duration(120_000), "2m");
    }

    #[test]
    fn zsh_history_joins_continuations_and_reads_extended_lines() {
        let raw = b": 1700000000:0;git status\ngit status\necho a \\\nb\nls\n\\\n: not a stamp;x\n";
        let counts = parse_zsh_history(raw);
        assert_eq!(counts.get("git status"), Some(&2));
        assert_eq!(counts.get("echo a \nb"), Some(&1));
        assert!(!counts.contains_key("ls"));
        assert!(!counts.contains_key("\\"));
        assert_eq!(counts.get(": not a stamp;x"), Some(&1));
    }

    #[test]
    fn zsh_history_unmetafies() {
        // "é" = C3 A9; zsh writes A9 as 83 89.
        assert_eq!(unmetafy(&[b'c', 0xC3, 0x83, 0x89]), "cé");
    }
}
