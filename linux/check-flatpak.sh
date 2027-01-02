#!/bin/bash
# Install the .flatpak for this user and record inside its sandbox, first a
# synthetic video and then an X11 desktop. It needs a configured Videos folder.
# Usage: check-flatpak.sh FILE
set -euo pipefail
id=dev.midu.Midulive
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y --noninteractive "$1" | tail -n 3
flatpak run "$id" --version
# No test machine has a GPU, but its encoders need these from the runtime.
flatpak run --command=bash "$id" -c 'ls /usr/lib/*/gstreamer-1.0/libgst{va,nvcodec}.so'

log=$(mktemp)
trap 'rm -f "$log"' EXIT
# check PATTERN MINIMUM_SIZE COMMAND...
check() {
  timeout 60s "${@:3}" 2>/dev/null | tee "$log"
  grep -q "$1" "$log"
  # This path only exists out here if the recording outlives the sandbox.
  file=$(sed -n 's/.* dropped packets · //p' "$log")
  test "$(stat -c %s "$file")" -gt "$2"
}
check ' 600 frames .* 0 dropped ' 100000 \
  flatpak run "$id" --selftest --encoder cpu
check ' 0 dropped ' 1000 \
  xvfb-run -a -s '-screen 0 1280x720x24' \
  flatpak run "$id" --record --source x11 --encoder cpu --height 720 --seconds 4
