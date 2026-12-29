use crate::settings::Settings;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// One schema, written in its final shape: this database starts empty, so the Bun app's
/// three migrations collapse into the tables they ended at.
///
/// There is no `terminal` table. It only ever mirrored the live PTYs and was wiped at every
/// boot; with one process the session map *is* that list. `tab` is the opposite — it exists
/// to outlive the shell, so History can show what was open and Bookmark can reopen it.
const SCHEMA_V1: &str = r#"
CREATE TABLE project (
  id          INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,
  color       TEXT,
  icon        TEXT,
  sort_order  INTEGER NOT NULL DEFAULT 0,
  collapsed   INTEGER NOT NULL DEFAULT 0,
  created_at  INTEGER NOT NULL
);

-- A project is a group label, not a folder: two repositories that ship one product belong
-- under one name.
CREATE TABLE folder (
  id          INTEGER PRIMARY KEY,
  project_id  INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  path        TEXT    NOT NULL,
  name        TEXT    NOT NULL,
  sort_order  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_folder_project ON folder(project_id, sort_order);
CREATE UNIQUE INDEX idx_folder_path ON folder(project_id, path);

CREATE TABLE preset (
  id          INTEGER PRIMARY KEY,
  project_id  INTEGER NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  name        TEXT    NOT NULL,
  hotkey      TEXT,
  sort_order  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE preset_step (
  id          INTEGER PRIMARY KEY,
  preset_id   INTEGER NOT NULL REFERENCES preset(id) ON DELETE CASCADE,
  title       TEXT    NOT NULL,
  cwd         TEXT    NOT NULL,
  command     TEXT    NOT NULL,
  wait_for    TEXT,
  wait_ms     INTEGER NOT NULL DEFAULT 0,
  sort_order  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE command (
  id           INTEGER PRIMARY KEY,
  project_id   INTEGER REFERENCES project(id) ON DELETE SET NULL,
  text         TEXT    NOT NULL,
  cwd          TEXT,
  run_count    INTEGER NOT NULL DEFAULT 1,
  last_run_at  INTEGER NOT NULL,
  first_run_at INTEGER NOT NULL,
  fail_count   INTEGER NOT NULL DEFAULT 0,
  pinned       INTEGER NOT NULL DEFAULT 0,
  -- The uniqueness key, because NULL is never equal to NULL. A plain UNIQUE over
  -- (project_id, text) does not constrain the ungrouped rows at all, and the seed from
  -- ~/.zsh_history lands entirely in that bucket. Guarded by a test in history.rs.
  project_key  INTEGER GENERATED ALWAYS AS (COALESCE(project_id, 0)) VIRTUAL
);
CREATE UNIQUE INDEX idx_command_unique ON command(project_key, text);
CREATE INDEX idx_command_count  ON command(run_count DESC);
CREATE INDEX idx_command_recent ON command(last_run_at DESC);

CREATE TABLE tab (
  id          INTEGER PRIMARY KEY,
  project_id  INTEGER REFERENCES project(id) ON DELETE SET NULL,
  title       TEXT    NOT NULL,
  cwd         TEXT    NOT NULL,
  bookmarked  INTEGER NOT NULL DEFAULT 0,
  opened_at   INTEGER NOT NULL,
  closed_at   INTEGER
);
CREATE INDEX idx_tab_opened ON tab(opened_at DESC);
CREATE INDEX idx_tab_bookmarked ON tab(bookmarked, opened_at DESC);

CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
"#;

/// Run in order, once each. The version is SQLite's own `user_version`.
/// A group is what a sidebar row is: a named set of terminals, shown as the tab strip. Its
/// open tabs are respawned at boot, so quitting does not lose the arrangement.
const SCHEMA_V2: &str = r#"
CREATE TABLE grp (
  id          INTEGER PRIMARY KEY,
  name        TEXT,
  active_tab  INTEGER,
  created_at  INTEGER NOT NULL
);
ALTER TABLE tab ADD COLUMN grp_id INTEGER REFERENCES grp(id) ON DELETE SET NULL;
"#;

/// Where a tab sits on its strip. Without a column the order is the order rows were
/// inserted, so a strip dragged into shape goes back to chronological at the next launch —
/// and a dragged order that does not survive a quit is not an order, it is a hint.
const SCHEMA_V3: &str = r#"
ALTER TABLE tab ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
"#;

/// The same for the rail's rows. Groups were listed by id, which reads as "oldest first"
/// and cannot be changed — so the list had an order nobody chose.
const SCHEMA_V4: &str = r#"
ALTER TABLE grp ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
"#;

const MIGRATIONS: &[&str] = &[SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4];

pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    init(conn)
}

#[cfg(test)]
pub fn open_memory() -> Connection {
    init(Connection::open_in_memory().unwrap()).unwrap()
}

fn init(mut conn: Connection) -> Result<Connection> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(conn)
}

/// An open tab in a group is restored at boot. One without a group has nothing to come back
/// to; left alone it would sit in History claiming to be live.
pub fn close_stale_tabs(conn: &Connection) {
    let _ = conn.execute("UPDATE tab SET closed_at = ?1 WHERE closed_at IS NULL AND grp_id IS NULL", [crate::paths::now_ms()]);
}

pub fn get_setting(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0)).optional().ok().flatten()
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) {
    let _ = conn.execute(
        "INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    );
}

/// Unknown or malformed values fall back field by field (`serde(default)`), and a blob that
/// does not parse at all falls back whole — a bad setting must never stop the app booting.
pub fn load_settings(conn: &Connection) -> Settings {
    get_setting(conn, "settings").and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

pub fn save_settings(conn: &Connection, settings: &Settings) {
    if let Ok(raw) = serde_json::to_string(settings) {
        set_setting(conn, "settings", &raw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_once_and_round_trips_settings() {
        let conn = open_memory();
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());

        let mut s = load_settings(&conn);
        assert_eq!(s, Settings::default());
        s.sidebar_width = 311.0;
        save_settings(&conn, &s);
        assert_eq!(load_settings(&conn).sidebar_width, 311.0);

        // A partial or stale blob keeps what it can.
        set_setting(&conn, "settings", r#"{"fontSize":15,"sidebarPanel":"command"}"#);
        assert_eq!(load_settings(&conn), Settings::default());
        set_setting(&conn, "settings", r#"{"fontSize":15}"#);
        assert_eq!(load_settings(&conn).font_size, 15.0);
    }
}
