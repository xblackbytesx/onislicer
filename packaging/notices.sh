#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Writes the third-party license notices for one system's downloads. Needs cargo-about, which the
# builder image has.
#   notices.sh windows|macos|linux OUT_FILE
set -euo pipefail
case "$1" in
linux) targets=(x86_64-unknown-linux-gnu) ;;
windows) targets=(x86_64-pc-windows-msvc) ;;
macos) targets=(aarch64-apple-darwin x86_64-apple-darwin) ;;
*) echo "no targets for $1" >&2; exit 1 ;;
esac
args=()
for t in "${targets[@]}"; do args+=(--target "$t"); done
out=$(realpath "$2")
cd "$(dirname "$0")/.."
cargo about generate --locked --fail --workspace "${args[@]}" -c packaging/about.toml \
	packaging/about.hbs -o "$out"
