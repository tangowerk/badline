#!/usr/bin/env bash
# Build the working tree (dist profile, like the release archives) and install it
# as the pacman package badline-bin, version <crate version>.r<commits since the
# last tag>.g<hash>[.dirty] – a later release (0.0.7 > 0.0.6.r5…) replaces it.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo build --profile dist -p badline-cli --locked
ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
tag=$(git describe --tags --abbrev=0 2>/dev/null || true)
n=$(git rev-list --count ${tag:+$tag..}HEAD)
hash=$(git rev-parse --short HEAD)
dirty=$(git diff --quiet HEAD -- crates Cargo.toml Cargo.lock packaging || echo .dirty)
pkgver="$ver.r$n.g$hash$dirty"
work=${XDG_CACHE_HOME:-$HOME/.cache}/badline-local-pkg
rm -rf "$work"
mkdir -p "$work"
cat > "$work/PKGBUILD" <<PKG
pkgname=badline-bin
pkgver=$pkgver
pkgrel=1
pkgdesc="Cycle-exact Commodore 64 emulator (local build of $hash)"
arch=('x86_64' 'aarch64')
url="https://github.com/tangowerk/badline"
license=('MIT' 'Apache-2.0')
depends=('alsa-lib' 'systemd-libs' 'libgcc' 'glibc' 'libxkbcommon' 'hicolor-icon-theme')
provides=('badline')
conflicts=('badline')
options=('!debug')

package() {
  install -Dm755 "$root/target/dist/badline" "\$pkgdir/usr/bin/badline"
  install -Dm644 "$root/packaging/linux/badline.desktop" "\$pkgdir/usr/share/applications/badline.desktop"
  install -Dm644 "$root/crates/badline-cli/assets/icon/badline.svg" "\$pkgdir/usr/share/icons/hicolor/scalable/apps/badline.svg"
  install -Dm644 "$root/crates/badline-cli/assets/icon/badline-256.png" "\$pkgdir/usr/share/icons/hicolor/256x256/apps/badline.png"
  install -Dm644 "$root/LICENSE-MIT" "\$pkgdir/usr/share/licenses/badline-bin/LICENSE-MIT"
  install -Dm644 "$root/LICENSE-APACHE" "\$pkgdir/usr/share/licenses/badline-bin/LICENSE-APACHE"
  install -Dm644 "$root/THIRD-PARTY-LICENSES.txt" "\$pkgdir/usr/share/licenses/badline-bin/THIRD-PARTY-LICENSES.txt"
}
PKG
(cd "$work" && makepkg -f --noconfirm >/dev/null)
sudo pacman -U --noconfirm "$work"/badline-bin-"$pkgver"-1-*.pkg.tar.zst
badline --version
