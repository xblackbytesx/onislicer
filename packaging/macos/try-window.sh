#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Opens the installed app the way Finder does, and checks that files reach it and that it does not
# quit with unsaved work. Leaves the app's log and pictures of the screen in OUT_DIR.
#   try-window.sh OUT_DIR
set -euo pipefail
cd "$(dirname "$0")/../.."
APP=/Applications/OniSlicer.app
mkdir -p "$1"
OUT=$(cd "$1" && pwd)
LOG=$OUT/app.log
: >"$LOG"

# Waits for the app to say something in its log.
said() {
	for _ in $(seq 60); do
		! grep -qF "$1" "$LOG" || return 0
		sleep 1
	done
	echo "the app never said: $1" >&2
	cat "$LOG" >&2
	screencapture -x "$OUT/failed.png" || true
	return 1
}

/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP"
# A project by its type alone, as a double click does. It is not a real one, but the app saying
# so proves that it got the file it was started with.
echo "not a project" >"$OUT/broken.oni"
open --env RUST_LOG=onislicer=info --stderr "$LOG" "$OUT/broken.oni"
said "broken.oni"
# A file for the app that is already running.
python3 packaging/cube.py "$OUT/cube.stl"
open -a "$APP" "$OUT/cube.stl"
said "Added cube"
sleep 5
screencapture -x "$OUT/window.png" || echo "no picture of the screen"

# The cube is unsaved work, so asked to quit the app stays and asks.
osascript -e 'with timeout of 10 seconds' \
	-e 'tell application id "com.onislicer.OniSlicer" to quit' -e 'end timeout' || true
sleep 3
screencapture -x "$OUT/quit.png" || echo "no picture of the screen"
pgrep -x onislicer >/dev/null || { echo "it quit without asking about unsaved work" >&2; exit 1; }
grep -qF "Asked to quit" "$LOG" || echo "::warning::macOS did not let the script ask the app to quit"
pkill -x onislicer
