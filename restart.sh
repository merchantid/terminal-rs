#!/bin/sh
# Dev loop: rebuild the bundle, quit the running app, open the new one.
set -e
cd "$(dirname "$0")"
./bundle.sh >/dev/null
osascript -e 'tell application id "local.terminal-rs.app" to quit' 2>/dev/null || true
for _ in 1 2 3 4 5 6 7 8 9 10; do pgrep -f "Terminal.app/Contents/MacOS/terminal-rs" >/dev/null || break; sleep 0.3; done
pkill -f "Terminal.app/Contents/MacOS/terminal-rs" 2>/dev/null || true
open target/release/Terminal.app
