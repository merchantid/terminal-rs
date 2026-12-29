# terminal-rs

A light terminal for macOS: terminals grouped by project, one-click presets, command history from the shell itself, bookmarks, find, and a command palette. Rust, [GPUI](https://www.gpui.rs) and `alacritty_terminal`, one process.

**Download:** the latest `Terminal-…-macos-universal.zip` from [Releases](https://github.com/merchantid/terminal-rs/releases), unzip, move `Terminal.app` to Applications. It is signed and notarized, and keeps itself up to date: new versions download in the background and install when you quit.

## Build

```bash
cargo run                # dev
cargo test
./restart.sh             # dev bundle: build, quit the running app, open the new one
```

Data lives in `~/Library/Application Support/local.terminal-rs.app/`. Set `TERMINAL_RS_HOME` to use another folder.

Repo rules and pitfalls: [AGENTS.md](AGENTS.md).

GPL-3.0 — the terminal element is adapted from [Zed](https://github.com/zed-industries/zed).
