#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Puts OniSlicer.app together from built programs. macOS only (codesign, PlistBuddy).
#   bundle.sh BIN_DIR APP_PATH [THIRD_PARTY_LICENSES]
set -euo pipefail
BIN_DIR=$1
APP=$2
LICENSES=${3:-}
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n1)

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/licenses"
cp "$BIN_DIR/onislicer" "$BIN_DIR/oni" "$APP/Contents/MacOS/"
cp "$ROOT/crates/oni-gui/assets/icon.icns" "$APP/Contents/Resources/icon.icns"
cp "$ROOT/LICENSE" "$ROOT/NOTICE" "$ROOT/TRADEMARKS.md" "$APP/Contents/Resources/licenses/"
[ -z "$LICENSES" ] || cp "$LICENSES" "$APP/Contents/Resources/licenses/THIRD-PARTY-LICENSES.txt"

PLIST="$APP/Contents/Info.plist"
cp "$ROOT/packaging/Info.plist" "$PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" -c "Set :CFBundleVersion $VERSION" "$PLIST"
plutil -lint "$PLIST"

# An ad-hoc signature: Apple Silicon starts nothing without one. It does not say who made the app,
# so macOS still asks the user to allow it (README, Install).
codesign --force --sign - "$APP/Contents/MacOS/oni"
codesign --force --sign - "$APP"
codesign --verify --strict --verbose=2 "$APP"
