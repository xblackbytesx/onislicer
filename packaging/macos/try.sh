#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Installs the disk image on this Mac and runs both programs. For a CI machine: it writes to
# /Applications. try-window.sh goes on from here.
#   try.sh DMG_DIR
set -euo pipefail
cd "$(dirname "$0")/../.."
APP=/Applications/OniSlicer.app
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

[ ! -e "$APP" ] || { echo "$APP is already there" >&2; exit 1; }
hdiutil attach -nobrowse -readonly -mountpoint "$WORK/dmg" "$1"/*.dmg
cp -R "$WORK/dmg/OniSlicer.app" /Applications/
hdiutil detach "$WORK/dmg" || hdiutil detach -force "$WORK/dmg"
codesign --verify --strict "$APP"

"$APP/Contents/MacOS/onislicer" --version
python3 packaging/cube.py "$WORK/cube.stl"
"$APP/Contents/MacOS/oni" slice "$WORK/cube.stl" --printer elegoo/saturn-3-ultra \
	--layer-height 50 -o "$WORK/cube.goo"
test -s "$WORK/cube.goo"
