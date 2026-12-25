#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Installs the package from dist/release in a clean container of the given distribution and runs
# both programs. No window: a container has no screen.
#   try.sh debian:12
set -euo pipefail
cd "$(dirname "$0")/../.."
case "$1" in
debian* | ubuntu*) install='apt-get update -q && apt-get install -yq --no-install-recommends /release/*.deb' ;;
fedora*) install='dnf install -yq --setopt=install_weak_deps=False /release/*.rpm' ;;
opensuse*) install='zypper -nq --no-gpg-checks install --no-recommends --allow-unsigned-rpm /release/*.rpm' ;;
archlinux*) install='pacman -Syu --noconfirm && pacman -U --noconfirm /release/*.pkg.tar.zst' ;;
*) echo "no install command for $1" >&2; exit 1 ;;
esac
"${DOCKER:-docker}" run --rm -v "$PWD/dist/release":/release:ro "$1" sh -ec "
	$install
	onislicer --version
	oni profiles list | head -n 5
	test -f /usr/share/applications/onislicer.desktop
	# The AppImage needs FUSE to mount itself, which a container lacks: unpack it instead.
	cd /tmp && /release/*.AppImage --appimage-extract > /dev/null && squashfs-root/AppRun --version
	# Everything the app loads when it starts must have come with the package.
	for lib in libxkbcommon.so.0 libxkbcommon-x11.so.0 libwayland-client.so.0 libwayland-egl.so.1 \
		libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libEGL.so.1 libdbus-1.so.3; do
		ldconfig -p | grep -q \"\$lib \" || { echo \"missing \$lib\"; exit 1; }
	done"
