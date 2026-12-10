#!/usr/bin/env bash
# Installs the latest OpenProof for Mac (Apple silicon) and opens it:
#   curl -fsSL https://raw.githubusercontent.com/JamesHuckle/OpenProof/main/scripts/install-macos.sh | bash
# No sudo: it goes in /Applications, or ~/Applications when that is not
# writable (OPENPROOF_INSTALL_DIR picks another folder, OPENPROOF_ZIP_URL
# another download). Files curl downloads are not quarantined, so macOS
# opens the app without the "Open Anyway" step.
set -euo pipefail
[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo "OpenProof for Mac needs an Apple-silicon Mac." >&2; exit 1; }
url=${OPENPROOF_ZIP_URL:-https://github.com/JamesHuckle/OpenProof/releases/latest/download/OpenProof-macOS.zip}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
echo "Downloading $url"
curl -fsSL "$url" -o "$work/OpenProof-macOS.zip"
ditto -x -k "$work/OpenProof-macOS.zip" "$work"
apps=${OPENPROOF_INSTALL_DIR:-/Applications}
[ -w "$apps" ] || { apps="$HOME/Applications"; mkdir -p "$apps"; }
# Quit the copy being replaced, if it is running (not other copies).
for pid in $(pgrep -x openproof); do
  [ "$(ps -o comm= -p "$pid")" = "$apps/OpenProof.app/Contents/MacOS/openproof" ] && kill "$pid"
done || true
rm -rf "$apps/OpenProof.app"
ditto "$work/OpenProof.app" "$apps/OpenProof.app"
echo "Installed $apps/OpenProof.app; opening it. Next: allow it under System Settings > Privacy & Security > Accessibility, then set your Gemini API key from its menu-bar icon."
open "$apps/OpenProof.app"
