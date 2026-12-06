#!/usr/bin/env bash
# Usage: gen.sh <version without v> <sha256 x86_64 tarball> <sha256 aarch64 tarball> <out dir>
# Writes PKGBUILD and .SRCINFO for the Arch package badline-bin (attached to
# each GitHub release; not published in the AUR).
set -euo pipefail
ver=$1 x86=$2 arm=$3 out=$4
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
sed -e "s/@PKGVER@/$ver/" -e "s/@SHA_X86_64@/$x86/" -e "s/@SHA_AARCH64@/$arm/" \
  "$here/PKGBUILD.in" > "$out/PKGBUILD"
rel="https://github.com/tangowerk/badline/releases/download/v$ver"
cat > "$out/.SRCINFO" <<SRC
pkgbase = badline-bin
	pkgdesc = Cycle-exact Commodore 64 emulator (prebuilt release binary)
	pkgver = $ver
	pkgrel = 1
	url = https://github.com/tangowerk/badline
	arch = x86_64
	arch = aarch64
	license = MIT
	license = Apache-2.0
	depends = alsa-lib
	depends = systemd-libs
	depends = libgcc
	depends = glibc
	depends = libxkbcommon
	depends = hicolor-icon-theme
	optdepends = wayland: Wayland sessions
	optdepends = libx11: X11 sessions
	optdepends = libxcursor: X11 sessions
	optdepends = libxi: X11 sessions
	optdepends = libxkbcommon-x11: X11 sessions
	optdepends = vulkan-icd-loader: Vulkan rendering
	optdepends = libglvnd: OpenGL rendering
	options = !debug
	provides = badline
	conflicts = badline
	source_x86_64 = $rel/badline-v$ver-x86_64-unknown-linux-gnu.tar.gz
	sha256sums_x86_64 = $x86
	source_aarch64 = $rel/badline-v$ver-aarch64-unknown-linux-gnu.tar.gz
	sha256sums_aarch64 = $arm

pkgname = badline-bin
SRC
