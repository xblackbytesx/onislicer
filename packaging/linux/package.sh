#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Turns the built Linux binaries into the release downloads, all from one staged tree.
# Runs inside the builder image (`make package-linux`), which carries the tools it needs.
#
#   package.sh BIN_DIR THIRD_PARTY_LICENSES OUT_DIR
#
# APPIMAGE_RUNTIME: the AppImage runtime for x86_64 (the image sets it).
set -euo pipefail

BIN_DIR=$(realpath "$1")
LICENSES=$(realpath "$2")
mkdir -p "$3"
OUT=$(realpath "$3")
RUNTIME=$(realpath "$APPIMAGE_RUNTIME")
ROOT=$(realpath "$(dirname "$0")/../..")

VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n1)
export VERSION
# The same input gives the same archives: every timestamp is the commit's.
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-0}"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# --- One tree, laid out as under /usr --------------------------------------------------------
USR="$WORK/usr"
install -Dm755 "$BIN_DIR/onislicer" "$USR/bin/onislicer"
install -Dm755 "$BIN_DIR/oni" "$USR/bin/oni"
install -Dm644 "$ROOT/packaging/onislicer.desktop" "$USR/share/applications/onislicer.desktop"
install -Dm644 "$ROOT/crates/oni-gui/assets/icon.png" "$USR/share/icons/hicolor/256x256/apps/onislicer.png"
install -Dm644 "$ROOT/packaging/linux/onislicer.xml" "$USR/share/mime/packages/onislicer.xml"
install -Dm644 "$ROOT/packaging/linux/com.onislicer.OniSlicer.metainfo.xml" \
	"$USR/share/metainfo/com.onislicer.OniSlicer.metainfo.xml"
for f in LICENSE NOTICE TRADEMARKS.md; do
	install -Dm644 "$ROOT/$f" "$USR/share/licenses/onislicer/$f"
done
install -Dm644 "$LICENSES" "$USR/share/licenses/onislicer/THIRD-PARTY-LICENSES.txt"

desktop-file-validate "$USR/share/applications/onislicer.desktop"
appstreamcli validate --no-net "$USR/share/metainfo/com.onislicer.OniSlicer.metainfo.xml"
grep -q "<release version=\"$VERSION\"" "$USR/share/metainfo/com.onislicer.OniSlicer.metainfo.xml" || {
	echo "the metainfo file has no <release> for $VERSION" >&2
	exit 1
}
[ "$("$USR/bin/onislicer" --version)" = "OniSlicer $VERSION" ]

# --- .deb, .rpm and the Arch package ---------------------------------------------------------
(
	cd "$WORK"
	for format in deb rpm archlinux; do
		nfpm package --config "$ROOT/packaging/linux/nfpm.yaml" --packager "$format" --target "$OUT/"
	done
)

# --- .tar.gz: run it from anywhere, or copy bin and share into ~/.local ------------------------
NAME="onislicer-$VERSION-linux-x86_64"
cp -r "$USR" "$WORK/$NAME"
tar -C "$WORK" --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
	-cf - "$NAME" | gzip -9n >"$OUT/$NAME.tar.gz"

# --- AppImage --------------------------------------------------------------------------------
# Nothing to bundle: the app links only the C library and loads the desktop's own Wayland, X11,
# Vulkan and D-Bus libraries when it starts. An AppImage is the runtime followed by a squashfs.
APPDIR="$WORK/AppDir"
mkdir -p "$APPDIR"
cp -r "$USR" "$APPDIR/usr"
rm "$APPDIR/usr/bin/oni"
ln -s usr/bin/onislicer "$APPDIR/AppRun"
ln -s usr/share/applications/onislicer.desktop "$APPDIR/onislicer.desktop"
cp "$USR/share/icons/hicolor/256x256/apps/onislicer.png" "$APPDIR/onislicer.png"
ln -s onislicer.png "$APPDIR/.DirIcon"
mksquashfs "$APPDIR" "$WORK/app.squashfs" -root-owned -noappend -comp zstd -quiet -no-progress
cat "$RUNTIME" "$WORK/app.squashfs" >"$OUT/OniSlicer-$VERSION-x86_64.AppImage"
chmod 755 "$OUT/OniSlicer-$VERSION-x86_64.AppImage"

(cd "$OUT" && sha256sum -- *"$VERSION"* >SHA256SUMS && cat SHA256SUMS)
