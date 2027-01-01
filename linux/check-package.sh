#!/bin/bash
# Install the package in /package on a clean distribution and record with it.
# Only for disposable containers: it installs system packages.
set -euo pipefail
if command -v apt-get >/dev/null; then
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends /package/*.deb >/dev/null
else
  dnf -y -q install --setopt=install_weak_deps=False --nogpgcheck /package/*.rpm
fi
midulive --version
out=$(mktemp -d)
timeout 60s midulive --selftest --encoder cpu --output "$out" 2>/dev/null | tee "$out/log"
grep -q ' 600 frames .* 0 dropped ' "$out/log"
test "$(find "$out" -name '*.mp4' -size +100k | wc -l)" = 1
