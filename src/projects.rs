use crate::paths::{basename, now_ms};
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// A group. Not a folder — a project is a label that gathers terminals, and the folders
/// below are things put *into* it, however many.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub collapsed: bool,
    pub folders: Vec<Folder>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub id: i64,
    pub project_id: i64,
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub steps: Vec<PresetStep>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct PresetStep {
    pub title: String,
    pub cwd: String,
    pub command: String,
    /// Regex tested against the *stripped* output of this step's terminal.
    pub wait_for: Option<String>,
    pub wait_ms: i64,
}

/// One folder in the Open browser. Nothing here says which project it belongs to: a folder
/// may be filed under several.
#[derive(Clone, Debug, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_git: bool,
}

// ---- git -------------------------------------------------------------------------------

/// Read straight out of `.git/HEAD` — no process, so it is cheap enough to ask every time.
pub fn git_branch(root: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(root).join(".git/HEAD")).ok()?;
    let text = text.trim();
    Some(match text.strip_prefix("ref:") {
        Some(reference) => reference.trim().trim_start_matches("refs/heads/").to_string(),
        None => text.chars().take(7).collect(),
    })
}

/// Costs a process, so the caller runs it off the main thread and caches the answer.
/// Deliberately not a watcher: one `git status` rewrites files under `.git` dozens of times.
pub fn git_dirty(root: &str) -> bool {
    std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .stderr(std::process::Stdio::null())
        .output()
        .map(|o| o.stdout.iter().any(|b| !b.is_ascii_whitespace()))
        .unwrap_or(false)
}

// ---- ports seen in output --------------------------------------------------------------

/// Which ports each project's terminals have announced. Finding them in the output is
/// `session::find_ports`; this only remembers what was found.
#[derive(Default)]
pub struct Ports(HashMap<i64, BTreeSet<u16>>);

impl Ports {
    /// True when any of `found` is new for this project.
    pub fn add(&mut self, project_id: i64, found: &[u16]) -> bool {
        let set = self.0.entry(project_id).or_default();
        found.iter().fold(false, |added, port| set.insert(*port) | added)
    }

    pub fn of(&self, project_id: i64) -> Vec<u16> {
        self.0.get(&project_id).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }

    pub fn clear(&mut self, project_id: i64) {
        self.0.remove(&project_id);
    }
}

// ---- projects and folders --------------------------------------------------------------

pub fn list_projects(conn: &Connection) -> Vec<Project> {
    let mut folders: BTreeMap<i64, Vec<Folder>> = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare_cached("SELECT id, project_id, path, name FROM folder ORDER BY sort_order, id") {
        let rows = stmt.query_map([], |r| Ok(Folder { id: r.get(0)?, project_id: r.get(1)?, path: r.get(2)?, name: r.get(3)? }));
        for f in rows.into_iter().flatten().flatten() {
            folders.entry(f.project_id).or_default().push(f);
        }
    }
    let Ok(mut stmt) = conn.prepare_cached("SELECT id, name, color, icon, collapsed FROM project ORDER BY sort_order, id") else {
        return Vec::new();
    };
    stmt.query_map([], |r| {
        let id: i64 = r.get(0)?;
        Ok(Project {
            id,
            name: r.get(1)?,
            color: r.get(2)?,
            icon: r.get(3)?,
            collapsed: r.get::<_, i64>(4)? != 0,
            folders: folders.remove(&id).unwrap_or_default(),
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

pub fn create_project(conn: &Connection, name: &str) -> Result<i64> {
    let name = if name.trim().is_empty() { "Project" } else { name.trim() };
    Ok(conn.query_row(
        "INSERT INTO project (name, sort_order, created_at)
         VALUES (?1, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM project), ?2) RETURNING id",
        params![name, now_ms()],
        |r| r.get(0),
    )?)
}

pub fn rename_project(conn: &Connection, id: i64, name: &str) {
    if !name.trim().is_empty() {
        let _ = conn.execute("UPDATE project SET name = ?1 WHERE id = ?2", params![name.trim(), id]);
    }
}

pub fn set_project_look(conn: &Connection, id: i64, color: Option<&str>, icon: Option<&str>) {
    let _ = conn.execute("UPDATE project SET color = ?1, icon = ?2 WHERE id = ?3", params![color, icon, id]);
}

pub fn set_project_collapsed(conn: &Connection, id: i64, collapsed: bool) {
    let _ = conn.execute("UPDATE project SET collapsed = ?1 WHERE id = ?2", params![collapsed, id]);
}

pub fn delete_project(conn: &mut Connection, id: i64) -> Result<()> {
    let tx = conn.transaction()?;
    // `command.project_id` is ON DELETE SET NULL — history outlives the project, moved to
    // the ungrouped bucket. But SET NULL runs as a real UPDATE, and if that bucket already
    // has the same text the UPDATE collides with the unique index and the whole DELETE is
    // rolled back with no project removed. So merge into the existing row by hand first.
    tx.execute(
        "UPDATE command SET
           run_count    = command.run_count + m.run_count,
           fail_count   = command.fail_count + m.fail_count,
           last_run_at  = MAX(command.last_run_at, m.last_run_at),
           first_run_at = MIN(command.first_run_at, m.first_run_at),
           pinned       = MAX(command.pinned, m.pinned)
         FROM (SELECT text, run_count, fail_count, last_run_at, first_run_at, pinned FROM command WHERE project_id = ?1) AS m
         WHERE command.project_id IS NULL AND command.text = m.text",
        [id],
    )?;
    tx.execute(
        "DELETE FROM command WHERE project_id = ?1
           AND text IN (SELECT text FROM command WHERE project_id IS NULL)",
        [id],
    )?;
    tx.execute("DELETE FROM project WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

/// Adding the same path twice is a no-op, not an error: the folder is in there.
pub fn add_folder(conn: &Connection, project_id: i64, path: &str) -> bool {
    let path = path.trim_end_matches('/');
    conn.execute(
        "INSERT INTO folder (project_id, path, name, sort_order)
         VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM folder WHERE project_id = ?1))
         ON CONFLICT (project_id, path) DO NOTHING",
        params![project_id, path, basename(path)],
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

pub fn remove_folder(conn: &Connection, id: i64) {
    let _ = conn.execute("DELETE FROM folder WHERE id = ?1", [id]);
}

/// Folders always land *in* a project — an existing one, or a new group made here. A
/// repository with a `dev` script arrives with a working Run button.
pub fn add_folders(conn: &mut Connection, project_id: Option<i64>, project_name: &str, paths: &[String]) -> Result<i64> {
    let target = match project_id {
        Some(id) => id,
        None => create_project(conn, project_name)?,
    };
    for path in paths {
        if add_folder(conn, target, path) && let Some((name, steps)) = suggest_preset(path) {
            save_preset(conn, None, target, &name, &steps)?;
        }
    }
    Ok(target)
}

// ---- bulk import -----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub path: String,
    pub name: String,
    pub branch: Option<String>,
}

fn subdirs(root: &str) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut out: Vec<(String, String)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            // `.git` and `node_modules` are noise between the reader and the folder they want.
            if name.starts_with('.') || name == "node_modules" || !e.path().is_dir() {
                return None;
            }
            Some((name, e.path().to_string_lossy().into_owned()))
        })
        .collect();
    out.sort_by_key(|(name, _)| name.to_lowercase());
    out
}

/// One level down only. `~/project` holds well over a hundred repositories; adding them one
/// dialog at a time is a half-hour of clicking that never actually gets done.
pub fn scan_for_projects(root: &str) -> Vec<Candidate> {
    subdirs(root)
        .into_iter()
        .filter(|(_, path)| Path::new(path).join(".git").exists())
        .map(|(name, path)| Candidate { branch: git_branch(&path), path, name })
        .collect()
}

pub fn read_scripts(root: &str) -> Vec<String> {
    std::fs::read_to_string(Path::new(root).join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|pkg| pkg.get("scripts")?.as_object().map(|s| s.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Turns a repository's `scripts` into a runnable preset — named after the folder, because
/// a project can hold several and three presets all called "Run" is a menu to guess at.
pub fn suggest_preset(root: &str) -> Option<(String, Vec<PresetStep>)> {
    let scripts = read_scripts(root);
    let dev = ["dev", "start", "serve"].into_iter().find(|name| scripts.iter().any(|s| s == name))?;
    let name = basename(root).to_string();
    Some((
        name.clone(),
        vec![PresetStep { title: name, cwd: root.to_string(), command: format!("bun run {dev}"), wait_for: None, wait_ms: 0 }],
    ))
}

// ---- presets ---------------------------------------------------------------------------

pub fn list_presets(conn: &Connection) -> Vec<Preset> {
    let mut steps: BTreeMap<i64, Vec<PresetStep>> = BTreeMap::new();
    if let Ok(mut stmt) =
        conn.prepare_cached("SELECT preset_id, title, cwd, command, wait_for, wait_ms FROM preset_step ORDER BY sort_order, id")
    {
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, PresetStep { title: r.get(1)?, cwd: r.get(2)?, command: r.get(3)?, wait_for: r.get(4)?, wait_ms: r.get(5)? }))
        });
        for (id, step) in rows.into_iter().flatten().flatten() {
            steps.entry(id).or_default().push(step);
        }
    }
    let Ok(mut stmt) = conn.prepare_cached("SELECT id, project_id, name FROM preset ORDER BY sort_order, id") else {
        return Vec::new();
    };
    stmt.query_map([], |r| {
        let id: i64 = r.get(0)?;
        Ok(Preset { id, project_id: r.get(1)?, name: r.get(2)?, steps: steps.remove(&id).unwrap_or_default() })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

pub fn save_preset(conn: &mut Connection, id: Option<i64>, project_id: i64, name: &str, steps: &[PresetStep]) -> Result<i64> {
    let tx = conn.transaction()?;
    let id = match id {
        Some(id) => {
            tx.execute("UPDATE preset SET name = ?1 WHERE id = ?2", params![name, id])?;
            tx.execute("DELETE FROM preset_step WHERE preset_id = ?1", [id])?;
            id
        }
        None => tx.query_row(
            "INSERT INTO preset (project_id, name, sort_order)
             VALUES (?1, ?2, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM preset WHERE project_id = ?1)) RETURNING id",
            params![project_id, name],
            |r| r.get(0),
        )?,
    };
    for (index, step) in steps.iter().enumerate() {
        tx.execute(
            "INSERT INTO preset_step (preset_id, title, cwd, command, wait_for, wait_ms, sort_order) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, step.title, step.cwd, step.command, step.wait_for, step.wait_ms, index as i64],
        )?;
    }
    tx.commit()?;
    Ok(id)
}

// ---- folder browser (the Open page) ----------------------------------------------------

/// Directories only, no recursion: the Open page exists to pick a working directory.
pub fn list_dir(path: &str) -> Vec<DirEntry> {
    subdirs(path).into_iter().map(|(name, path)| DirEntry { is_git: Path::new(&path).join(".git").exists(), name, path }).collect()
}

/// A new folder inside `parent`. Taking only the last path component is the guard: the name
/// comes from a text field, and without it `../../etc` is a folder created two levels up.
/// Not recursive, so a name that already exists fails rather than silently doing nothing.
pub fn make_dir(parent: &str, name: &str) -> Result<DirEntry> {
    let clean = basename(name.trim());
    if clean.is_empty() || clean == "." || clean == ".." {
        bail!("A folder needs a name");
    }
    let full = Path::new(parent).join(clean);
    if full.exists() {
        bail!("{clean} already exists here");
    }
    std::fs::create_dir(&full)?;
    Ok(DirEntry { name: clean.to_string(), path: full.to_string_lossy().into_owned(), is_git: false })
}

// ---- the tab log -----------------------------------------------------------------------

/// A terminal that was opened at some point — still open, closed, or bookmarked.
#[derive(Clone, Debug, PartialEq)]
pub struct TabEntry {
    pub id: i64,
    pub project_id: Option<i64>,
    pub title: String,
    pub cwd: String,
    pub bookmarked: bool,
    pub opened_at: i64,
    /// None while the tab is still open.
    pub closed_at: Option<i64>,
}

pub fn list_tabs(conn: &Connection, bookmarked: bool, q: &str, by_name: bool) -> Vec<TabEntry> {
    let sql = format!(
        "SELECT id, project_id, title, cwd, bookmarked, opened_at, closed_at FROM tab
         WHERE (?1 = 0 OR bookmarked = 1) AND (?2 = '' OR title LIKE ?3 OR cwd LIKE ?3)
         ORDER BY {} LIMIT 200",
        if by_name { "title COLLATE NOCASE, opened_at DESC" } else { "opened_at DESC" }
    );
    let Ok(mut stmt) = conn.prepare_cached(&sql) else { return Vec::new() };
    stmt.query_map(params![bookmarked, q, format!("%{q}%")], |r| {
        Ok(TabEntry {
            id: r.get(0)?,
            project_id: r.get(1)?,
            title: r.get(2)?,
            cwd: r.get(3)?,
            bookmarked: r.get::<_, i64>(4)? != 0,
            opened_at: r.get(5)?,
            closed_at: r.get(6)?,
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct Group {
    pub id: i64,
    /// None until the reader names it; it then goes by its terminal's title.
    pub name: Option<String>,
    pub active_tab: Option<i64>,
}

pub fn list_groups(conn: &Connection) -> Vec<Group> {
    let Ok(mut stmt) = conn.prepare_cached("SELECT id, name, active_tab FROM grp ORDER BY sort_order, id") else { return Vec::new() };
    stmt.query_map([], |r| Ok(Group { id: r.get(0)?, name: r.get(1)?, active_tab: r.get(2)? })).map(|rows| rows.flatten().collect()).unwrap_or_default()
}

pub fn create_group(conn: &Connection, name: Option<&str>) -> Result<i64> {
    // Below the rows already in the rail, wherever they have been dragged to.
    Ok(conn.query_row(
        "INSERT INTO grp (name, created_at, sort_order) VALUES (?1, ?2, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM grp)) RETURNING id",
        params![name, now_ms()],
        |r| r.get(0),
    )?)
}

/// A group exists only while it holds an open tab: closing its last terminal closes it.
pub fn prune_groups(conn: &Connection) {
    let _ = conn.execute("DELETE FROM grp WHERE id NOT IN (SELECT grp_id FROM tab WHERE closed_at IS NULL AND grp_id IS NOT NULL)", []);
}

/// The tabs to respawn at boot: `(id, project, group, title, cwd)`, in strip order.
pub fn open_tabs(conn: &Connection) -> Vec<(i64, Option<i64>, i64, String, String)> {
    let Ok(mut stmt) =
        conn.prepare("SELECT id, project_id, grp_id, title, cwd FROM tab WHERE closed_at IS NULL AND grp_id IS NOT NULL ORDER BY sort_order, id")
    else {
        return Vec::new();
    };
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map(|rows| rows.flatten().collect()).unwrap_or_default()
}

pub fn open_tab(conn: &Connection, project_id: Option<i64>, group_id: i64, title: &str, cwd: &str) -> Result<i64> {
    // Behind whatever is already on that strip, not in front of it: a new tab appears
    // where the `+` button is, which is where the eye already is.
    Ok(conn.query_row(
        "INSERT INTO tab (project_id, grp_id, title, cwd, opened_at, sort_order)
         VALUES (?1, ?5, ?2, ?3, ?4, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM tab WHERE grp_id = ?5))
         RETURNING id",
        params![project_id, title, cwd, now_ms(), group_id],
        |r| r.get(0),
    )?)
}

/// Writes an order as positions. Both lists are short enough that rewriting all of them
/// beats working out which rows actually moved.
pub fn reorder_tabs(conn: &Connection, ids: &[i64]) {
    write_order(conn, "tab", ids);
}

pub fn reorder_projects(conn: &Connection, ids: &[i64]) {
    write_order(conn, "project", ids);
}

pub fn reorder_groups(conn: &Connection, ids: &[i64]) {
    write_order(conn, "grp", ids);
}

fn write_order(conn: &Connection, table: &str, ids: &[i64]) {
    let sql = format!("UPDATE {table} SET sort_order = ?1 WHERE id = ?2");
    for (index, id) in ids.iter().enumerate() {
        let _ = conn.execute(&sql, params![index as i64, id]);
    }
}

pub fn update_tab(conn: &Connection, id: i64, project_id: Option<i64>, title: &str, cwd: &str) {
    let _ = conn.execute("UPDATE tab SET project_id = ?1, title = ?2, cwd = ?3 WHERE id = ?4", params![project_id, title, cwd, id]);
}

pub fn close_tab(conn: &Connection, id: i64) {
    let _ = conn.execute("UPDATE tab SET closed_at = ?1 WHERE id = ?2", params![now_ms(), id]);
}

pub fn set_tab_bookmark(conn: &Connection, id: i64, bookmarked: bool) {
    let _ = conn.execute("UPDATE tab SET bookmarked = ?1 WHERE id = ?2", params![bookmarked, id]);
}

pub fn delete_tab(conn: &Connection, id: i64) {
    let _ = conn.execute("DELETE FROM tab WHERE id = ?1", [id]);
}

#[allow(dead_code)]
pub fn tab(conn: &Connection, id: i64) -> Option<(Option<i64>, String, String)> {
    conn.query_row("SELECT project_id, title, cwd FROM tab WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_memory;
    use crate::history::{HistoryQuery, HistorySort, list_history, record_command};

    fn tmp(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("terminal-rs-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn ports_are_remembered_once_per_project() {
        let mut ports = Ports::default();
        assert!(ports.add(1, &[2079, 80]));
        assert!(!ports.add(1, &[2079]));
        assert!(ports.add(1, &[2079, 3000]));
        assert_eq!(ports.of(1), vec![80, 2079, 3000]);
        assert!(ports.of(2).is_empty());
    }

    #[test]
    fn deleting_a_project_merges_its_history_into_ungrouped() {
        let mut conn = open_memory();
        let id = create_project(&conn, "p").unwrap();
        record_command(&conn, None, "/", "make").unwrap();
        record_command(&conn, Some(id), "/", "make").unwrap();
        record_command(&conn, Some(id), "/", "make").unwrap();
        record_command(&conn, Some(id), "/", "only here").unwrap();
        delete_project(&mut conn, id).unwrap();

        assert!(list_projects(&conn).is_empty());
        let rows = list_history(&conn, &HistoryQuery { sort: HistorySort::Count, ..Default::default() });
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].text.as_str(), rows[0].run_count, rows[0].project_id), ("make", 3, None));
        assert_eq!((rows[1].text.as_str(), rows[1].project_id), ("only here", None));
    }

    #[test]
    fn folders_are_unique_per_project_and_bring_a_preset() {
        let mut conn = open_memory();
        let root = tmp("folders");
        std::fs::write(format!("{root}/package.json"), r#"{"scripts":{"build":"x","start":"y"}}"#).unwrap();
        let id = add_folders(&mut conn, None, "Group", &[root.clone(), format!("{root}/")]).unwrap();

        let projects = list_projects(&conn);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "Group");
        assert_eq!(projects[0].folders.len(), 1, "same path twice is a no-op");
        let presets = list_presets(&conn);
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].project_id, id);
        assert_eq!(presets[0].steps[0].command, "bun run start");

        // Saving again replaces the steps rather than appending.
        save_preset(&mut conn, Some(presets[0].id), id, "renamed", &[PresetStep::default(), PresetStep::default()]).unwrap();
        let presets = list_presets(&conn);
        assert_eq!((presets[0].name.as_str(), presets[0].steps.len()), ("renamed", 2));
    }

    #[test]
    fn make_dir_cannot_escape_the_parent() {
        let root = tmp("mkdir");
        let made = make_dir(&root, "../../escape").unwrap();
        assert_eq!(made.path, format!("{root}/escape"));
        assert!(make_dir(&root, "escape").unwrap_err().to_string().contains("already exists"));
        for bad in ["", "  ", ".", "..", "a/.."] {
            assert!(make_dir(&root, bad).is_err(), "{bad:?}");
        }
        std::fs::create_dir(format!("{root}/.hidden")).unwrap();
        std::fs::create_dir(format!("{root}/node_modules")).unwrap();
        std::fs::create_dir_all(format!("{root}/repo/.git")).unwrap();
        std::fs::write(format!("{root}/repo/.git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        let listed = list_dir(&root);
        assert_eq!(listed.iter().map(|d| (d.name.as_str(), d.is_git)).collect::<Vec<_>>(), vec![("escape", false), ("repo", true)]);
        assert_eq!(scan_for_projects(&root), vec![Candidate { path: format!("{root}/repo"), name: "repo".into(), branch: Some("feat/x".into()) }]);
    }

    #[test]
    fn tab_log_filters_and_bookmarks() {
        let conn = open_memory();
        let g = create_group(&conn, None).unwrap();
        let a = open_tab(&conn, None, g, "api", "/srv/api").unwrap();
        let b = open_tab(&conn, None, g, "web", "/srv/web").unwrap();
        set_tab_bookmark(&conn, b, true);
        close_tab(&conn, a);
        assert_eq!(list_tabs(&conn, false, "", true).iter().map(|t| t.id).collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(list_tabs(&conn, true, "", false).len(), 1);
        assert_eq!(list_tabs(&conn, false, "srv/a", false)[0].id, a);
        assert!(list_tabs(&conn, false, "", false).iter().find(|t| t.id == a).unwrap().closed_at.is_some());
    }

    #[test]
    fn only_open_grouped_tabs_come_back_and_empty_groups_go() {
        let conn = crate::db::open_memory();
        let (kept, emptied) = (create_group(&conn, Some("api")).unwrap(), create_group(&conn, None).unwrap());
        let open = open_tab(&conn, None, kept, "api", "/srv/api").unwrap();
        let closed = open_tab(&conn, None, emptied, "web", "/srv/web").unwrap();
        close_tab(&conn, closed);
        // A tab from before groups existed: open in the log, but with nowhere to return to.
        conn.execute("INSERT INTO tab (title, cwd, opened_at) VALUES ('old', '/', 0)", []).unwrap();
        crate::db::close_stale_tabs(&conn);
        prune_groups(&conn);

        assert_eq!(open_tabs(&conn).iter().map(|t| (t.0, t.2)).collect::<Vec<_>>(), vec![(open, kept)]);
        assert_eq!(list_groups(&conn).iter().map(|g| g.id).collect::<Vec<_>>(), vec![kept]);
    }
}
