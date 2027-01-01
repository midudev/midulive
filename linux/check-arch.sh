#!/bin/bash
# Build the Arch package from this tree instead of a published tag, install it
# and record with it. Only for disposable containers.
set -euo pipefail
cd "$(dirname "$0")/.."
tag=$(sed -n 's/^_tag=//p' linux/packaging/PKGBUILD)
work=$(mktemp -d)
tar -czf "$work/midulive-$tag.tar.gz" --exclude=target --exclude=.git --transform "s|^\.|midulive-$tag|" \
  ./linux ./crates ./src ./docs/icon.png ./LICENSE ./NOTICE.md ./TRADEMARKS.md
# This tree is not the published archive, so its checksum does not apply.
sed "s/^sha256sums=.*/sha256sums=(SKIP)/" linux/packaging/PKGBUILD >"$work/PKGBUILD"
depends=() makedepends=()
# shellcheck source=/dev/null
source linux/packaging/PKGBUILD
pacman -Syu --noconfirm --needed base-devel "${depends[@]}" "${makedepends[@]}" >/dev/null
useradd -m builder
chown -R builder "$work"
cd "$work"
su builder -c 'makepkg --noconfirm'
pacman -U --noconfirm "$work"/midulive-[0-9]*.pkg.tar.zst
midulive --version
timeout 60s midulive --selftest --encoder cpu --output "$work" 2>/dev/null | tee "$work/log"
grep -q ' 600 frames .* 0 dropped ' "$work/log"
