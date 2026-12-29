#!/bin/sh
# Builds target/release/Terminal.app.
# Alone: a dev bundle of this machine's build, signed ad hoc — it never updates itself.
# From scripts/release.sh: BIN is the universal binary and SIGN the Developer ID.
set -e
cd "$(dirname "$0")"
[ -n "$BIN" ] || { cargo build --release; BIN=target/release/terminal-rs; }
app=target/release/Terminal.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$BIN" "$app/Contents/MacOS/terminal-rs"
cp assets/icon.icns "$app/Contents/Resources/"
printf 'APPL????' > "$app/Contents/PkgInfo"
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
<key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSAppleEventsUsageDescription</key><string>A program running in a terminal wants to control another app.</string>
</dict></plist>
PLIST
if [ -n "$SIGN" ]; then
	# Hardened runtime and a timestamp: notarization refuses a bundle without either.
	codesign --force --options runtime --timestamp --entitlements assets/entitlements.plist --sign "$SIGN" "$app"
else
	codesign --force --sign - "$app"
fi
echo "$app"
