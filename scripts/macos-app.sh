#!/usr/bin/env bash
# Builds OpenProof.app (a menu-bar app, no Dock icon) from this checkout.
#   scripts/macos-app.sh [OUT_DIR] [SIGNING_IDENTITY [KEYCHAIN]]
# Prints the .app path. Sign it with one stable certificate: macOS keeps the
# Accessibility switch only for the same signature; an ad-hoc build is a new
# app to macOS every time and silently loses it.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/target/macos}
identity=${2:-}
keychain=${3:-}
export PATH="$HOME/.cargo/bin:$PATH"
(cd "$root" && cargo build --release --quiet -p openproof)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
app="$out/OpenProof.app"
rm -rf "$app" && mkdir -p "$app/Contents/MacOS"
cp "$root/target/release/openproof" "$app/Contents/MacOS/openproof"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>com.openproof.app</string>
  <key>CFBundleName</key><string>OpenProof</string>
  <key>CFBundleDisplayName</key><string>OpenProof</string>
  <key>CFBundleExecutable</key><string>openproof</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
msg=$(codesign --force ${keychain:+--keychain "$keychain"} -s "${identity:--}" "$app" 2>&1) || { echo "$msg" >&2; exit 1; }
echo "$app"
