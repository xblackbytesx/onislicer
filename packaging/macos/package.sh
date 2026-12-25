#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Builds the macOS download: one disk image whose programs run on Apple Silicon and on Intel.
# Runs on a Mac with Rust and the Xcode command line tools.
#   package.sh THIRD_PARTY_LICENSES OUT_DIR
set -euo pipefail
LICENSES=$1
OUT=$2
cd "$(dirname "$0")/../.."
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n1)
# The oldest macOS it runs on, the same as LSMinimumSystemVersion.
MACOSX_DEPLOYMENT_TARGET=$(/usr/libexec/PlistBuddy -c "Print :LSMinimumSystemVersion" packaging/Info.plist)
export MACOSX_DEPLOYMENT_TARGET

cargo build --locked --release -p oni-gui -p oni-cli \
	--target aarch64-apple-darwin --target x86_64-apple-darwin

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/bin" "$WORK/dmg" "$OUT"
for program in onislicer oni; do
	lipo -create -output "$WORK/bin/$program" \
		"target/aarch64-apple-darwin/release/$program" "target/x86_64-apple-darwin/release/$program"
	lipo "$WORK/bin/$program" -verify_arch arm64 x86_64
	# Only what every Mac has may be linked, or the app would not start elsewhere.
	if otool -L "$WORK/bin/$program" | grep '^	' | grep -vE '^	(/usr/lib/|/System/Library/)'; then
		echo "$program links a library that is not part of macOS" >&2
		exit 1
	fi
done

packaging/macos/bundle.sh "$WORK/bin" "$WORK/dmg/OniSlicer.app" "$LICENSES"
[ "$("$WORK/dmg/OniSlicer.app/Contents/MacOS/onislicer" --version)" = "OniSlicer $VERSION" ]
ln -s /Applications "$WORK/dmg/Applications"

DMG="$OUT/OniSlicer-$VERSION-macos-universal.dmg"
# hdiutil now and then finds its own volume still busy; the next try works.
for try in 1 2 3; do
	hdiutil create -volname OniSlicer -srcfolder "$WORK/dmg" -format UDZO -ov "$DMG" && break
	[ "$try" -lt 3 ] || exit 1
	sleep 5
done
hdiutil verify -quiet "$DMG"
ls -l "$DMG"
