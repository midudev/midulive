#!/bin/bash
# Install the package in /package on a clean distribution and record with it.
# Arch gets the .tar.gz, with the dependencies of its PKGBUILD.
# Only for disposable containers: it installs system packages.
set -euo pipefail
if command -v apt-get >/dev/null; then
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends /package/*.deb >/dev/null
elif command -v pacman >/dev/null; then
  depends=()
  # shellcheck source=/dev/null
  source /linux/packaging/PKGBUILD
  pacman -Syu --noconfirm --needed "${depends[@]}" >/dev/null
  tar -xzf /package/*.tar.gz -C /usr/local/bin --strip-components=1
elif command -v zypper >/dev/null; then
  # The mirrors of a rolling distribution can fail for a moment while they update.
  for wait in 20 40 0; do
    zypper -n -q --gpg-auto-import-keys refresh >/dev/null && break
    sleep "$wait"
  done
  zypper -n -q --gpg-auto-import-keys install --no-recommends --allow-unsigned-rpm /package/*.rpm >/dev/null
else
  dnf -y -q install --setopt=install_weak_deps=False --nogpgcheck /package/*.rpm
fi
midulive --version
out=$(mktemp -d)
timeout 60s midulive --selftest --encoder cpu --output "$out" 2>/dev/null | tee "$out/log"
grep -q ' 600 frames .* 0 dropped ' "$out/log"
files=("$out"/*.mp4)
test "${#files[@]}" = 1
test "$(stat -c %s "${files[0]}")" -gt 100000
