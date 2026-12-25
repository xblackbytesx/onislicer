#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Prints the part of CHANGELOG.md about one version, for its release page.
#   release-notes.sh 0.1.0
set -euo pipefail
cd "$(dirname "$0")/.."
notes=$(awk -v v="## $1" '/^## /{on = ($0 == v || index($0, v " ") == 1); next} on' CHANGELOG.md)
[ -n "${notes//[[:space:]]/}" ] || { echo "CHANGELOG.md has nothing about $1" >&2; exit 1; }
printf '%s\n' "$notes"
