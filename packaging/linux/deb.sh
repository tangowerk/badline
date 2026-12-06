#!/usr/bin/env bash
# Usage: deb.sh <version without v> <rust target> <badline binary> <out dir>
# Builds badline_<version>_<arch>.deb (binary, desktop entry, icons, licenses).
set -euo pipefail
ver=$1 target=$2 bin=$3 out=$4
root=$(cd "$(dirname "$0")/../.." && pwd)
case "$target" in
  x86_64-*) arch=amd64 ;;
  aarch64-*) arch=arm64 ;;
  *) echo "no Debian arch for $target" >&2; exit 1 ;;
esac
d=$(mktemp -d)
install -Dm755 "$bin" "$d/usr/bin/badline"
install -Dm644 "$root/packaging/linux/badline.desktop" "$d/usr/share/applications/badline.desktop"
install -Dm644 "$root/crates/badline-cli/assets/icon/badline.svg" "$d/usr/share/icons/hicolor/scalable/apps/badline.svg"
install -Dm644 "$root/crates/badline-cli/assets/icon/badline-256.png" "$d/usr/share/icons/hicolor/256x256/apps/badline.png"
install -d "$d/usr/share/doc/badline"
install -m644 "$root/THIRD-PARTY-LICENSES.txt" "$d/usr/share/doc/badline/THIRD-PARTY-LICENSES.txt"
{
  echo "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
  echo "Upstream-Name: badline"
  echo "Source: https://github.com/tangowerk/badline"
  echo "Comment: The binary contains third-party open-source components (Rust crates,"
  echo " OpenH264, fonts); their licenses are in"
  echo " /usr/share/doc/badline/THIRD-PARTY-LICENSES.txt."
  echo
  echo "Files: *"
  echo "License: MIT or Apache-2.0"
  echo
  sed 's/^/ /; s/^ $/ ./' "$root/LICENSE-MIT"
} > "$d/usr/share/doc/badline/copyright"
size=$(du -sk "$d/usr" | cut -f1)
install -d "$d/DEBIAN"
cat > "$d/DEBIAN/control" <<CTL
Package: badline
Version: $ver
Section: games
Priority: optional
Architecture: $arch
Installed-Size: $size
Depends: libc6, libgcc-s1, libasound2 | libasound2t64, libudev1, libxkbcommon0
Recommends: libwayland-client0, libwayland-egl1, libegl1, libvulkan1
Suggests: libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon-x11-0
Maintainer: tangowerk <https://github.com/tangowerk/badline/issues>
Homepage: https://github.com/tangowerk/badline
Description: Cycle-exact Commodore 64 emulator
 badline emulates the C64 cycle by cycle: 6510, VIC-II, CIAs, SID with
 filters measured on real chips, true-drive 1541, datasette and cartridges.
CTL
mkdir -p "$out"
dpkg-deb --build --root-owner-group "$d" "$out/badline_${ver}_${arch}.deb"
rm -rf "$d"
