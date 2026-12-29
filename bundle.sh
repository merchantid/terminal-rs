#!/bin/sh
# Builds target/release/Terminal.app. Unsigned (ad-hoc): fine for this Mac, not for distribution.
set -e
cd "$(dirname "$0")"
cargo build --release
app=target/release/Terminal.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/terminal-rs "$app/Contents/MacOS/"
cp assets/icon.icns "$app/Contents/Resources/"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Terminal</string>
<key>CFBundleDisplayName</key><string>Terminal</string>
<key>CFBundleIdentifier</key><string>local.terminal-rs.app</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundleExecutable</key><string>terminal-rs</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
codesign --force --sign - "$app"
echo "$app"
