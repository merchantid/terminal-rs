#!/bin/sh
# Publishes the version in Cargo.toml: universal build, Developer ID signature, notarization,
# and a GitHub release that running copies update themselves from (src/update.rs).
#
# Runs on this Mac, not in CI: the Developer ID key lives in its keychain and stays there.
#   NOTARY_PROFILE=<notarytool keychain profile> scripts/release.sh
set -e
cd "$(dirname "$0")/.."
: "${NOTARY_PROFILE:?set NOTARY_PROFILE to a notarytool keychain profile}"
[ -z "$(git status --porcelain)" ] || { echo "working tree is dirty; commit first" >&2; exit 1; }

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
tag="v$version"
if gh release view "$tag" >/dev/null 2>&1; then echo "$tag is already released; bump the version in Cargo.toml" >&2; exit 1; fi
identity=${MAC_IDENTITY:-$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1)}
[ -n "$identity" ] || { echo "no Developer ID Application certificate in the keychain" >&2; exit 1; }

cargo test --locked
for target in aarch64-apple-darwin x86_64-apple-darwin; do
	MACOSX_DEPLOYMENT_TARGET=12.0 cargo build --release --locked --target "$target"
done
mkdir -p target/universal
lipo -create -output target/universal/terminal-rs target/aarch64-apple-darwin/release/terminal-rs target/x86_64-apple-darwin/release/terminal-rs

app=$(BIN=target/universal/terminal-rs SIGN="$identity" ./bundle.sh | tail -1)
codesign --verify --strict "$app"

out=target/dist
rm -rf "$out"; mkdir -p "$out"
# ditto, not zip: plain zip drops what the signature covers and the app arrives "damaged".
ditto -c -k --keepParent "$app" "$out/notarize.zip"
xcrun notarytool submit "$out/notarize.zip" --keychain-profile "$NOTARY_PROFILE" --wait
xcrun stapler staple "$app"
spctl -a -vv "$app"
rm "$out/notarize.zip"

# The name's ending is what the updater looks for; change both or neither.
zip="$out/Terminal-$version-macos-universal.zip"
ditto -c -k --keepParent "$app" "$zip"
git push origin HEAD
gh release create "$tag" "$zip" --target "$(git rev-parse HEAD)" --title "$tag" --generate-notes
echo "released $tag"
