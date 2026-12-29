use std::path::PathBuf;

/// Our own folder, not the Bun app's: two programs writing one SQLite file means two
/// migration lists that must never drift, and nothing fails loudly when they do.
/// `TERMINAL_RS_HOME` exists so a dev run and tests never touch the real store.
pub fn store_dir() -> PathBuf {
    let dir = std::env::var_os("TERMINAL_RS_HOME").map(PathBuf::from).unwrap_or_else(|| {
        home().join("Library/Application Support/local.terminal-rs.app")
    });
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `/Users/me/project/x` → `~/project/x`, for display only.
pub fn tilde(path: &str) -> String {
    let home = home();
    match path.strip_prefix(home.to_string_lossy().as_ref()) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

pub fn basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}
