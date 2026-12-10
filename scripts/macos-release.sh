#!/usr/bin/env bash
# Builds the Mac downloads for a GitHub Release: OpenProof-macOS.dmg (drag
# the app to Applications) and OpenProof-macOS.zip (for scripts/install-macos.sh),
# for Apple silicon, signed with the open-source release certificate.
#   MACOS_RELEASE_SIGNING_P12_BASE64=... MACOS_RELEASE_SIGNING_P12_PASSWORD=... scripts/macos-release.sh [OUT_DIR]
# The certificate goes into a temporary keychain, deleted when this ends.
# The app is not notarised: macOS asks once (Privacy & Security > Open Anyway).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/target/release-macos}
identity=${MACOS_RELEASE_SIGNING_IDENTITY:-JamesHuckle Open Source Release Signing}
: "${MACOS_RELEASE_SIGNING_P12_BASE64:?set it to the release certificate (.p12, base64)}"
: "${MACOS_RELEASE_SIGNING_P12_PASSWORD:?set it to the .p12 password}"
[ "$(uname -m)" = arm64 ] || { echo "build on an Apple-silicon Mac" >&2; exit 1; }

work=$(mktemp -d)
keychain="$work/openproof-release-signing.keychain-db"
keychain_password=$(uuidgen)
trap 'security delete-keychain "$keychain" 2>/dev/null; rm -rf "$work"' EXIT
printf '%s' "$MACOS_RELEASE_SIGNING_P12_BASE64" | base64 --decode > "$work/signing.p12"
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$work/signing.p12" -k "$keychain" -P "$MACOS_RELEASE_SIGNING_P12_PASSWORD" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" >/dev/null

mkdir -p "$out"
app=$("$root/scripts/macos-app.sh" "$work/build" "$identity" "$keychain")
rm -f "$out/OpenProof-macOS.zip" "$out/OpenProof-macOS.dmg"
ditto -c -k --keepParent "$app" "$out/OpenProof-macOS.zip"
mkdir "$work/dmg" && ditto "$app" "$work/dmg/OpenProof.app" && ln -s /Applications "$work/dmg/Applications"
hdiutil create -quiet -volname OpenProof -srcfolder "$work/dmg" -format UDZO "$out/OpenProof-macOS.dmg"
codesign --force --keychain "$keychain" -s "$identity" "$out/OpenProof-macOS.dmg"
echo "$out/OpenProof-macOS.dmg"
echo "$out/OpenProof-macOS.zip"
