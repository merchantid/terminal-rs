# terminal-rs

A light terminal for macOS: terminals grouped by project, one-click presets, command history from the shell itself, bookmarks, find, and a command palette. Rust, [GPUI](https://www.gpui.rs) and `alacritty_terminal`, one process.

```bash
cargo run                # dev
cargo test
./bundle.sh              # builds target/release/Terminal.app
```

Data lives in `~/Library/Application Support/local.terminal-rs.app/`. Set `TERMINAL_RS_HOME` to use another folder.

Repo rules and pitfalls: [AGENTS.md](AGENTS.md).

GPL-3.0 — the terminal element is adapted from [Zed](https://github.com/zed-industries/zed).
