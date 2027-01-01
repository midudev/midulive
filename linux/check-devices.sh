#!/bin/bash
# Run device tests against a throwaway display and audio server.
# Usage: check-devices.sh TEST_BINARY [filter]
set -euo pipefail
binary=$(realpath "$1")
filter=${2:-a_virtual_desktop}
work=$(mktemp -d)
export XDG_RUNTIME_DIR="$work/run" PULSE_SERVER="unix:$work/run/native" MIDULIVE_TEST_DEVICES=1
mkdir -m 700 "$XDG_RUNTIME_DIR"
pulseaudio -n --daemonize --exit-idle-time=-1 \
  --load="module-native-protocol-unix socket=$XDG_RUNTIME_DIR/native" \
  --load="module-null-sink sink_name=system_test rate=48000 channels=2" \
  --load="module-null-sink sink_name=microphone_test rate=48000 channels=2" \
  --load="module-sine sink=system_test frequency=880" \
  --load="module-sine sink=microphone_test frequency=440"
# The server may still be removing its own files.
trap 'pactl exit || true; rm -rf "$work" || { sleep 1; rm -rf "$work"; } || true' EXIT
pactl set-default-sink system_test
pactl set-default-source microphone_test.monitor
timeout 60s xvfb-run -a -s '-screen 0 1280x720x24' "$binary" --ignored "$filter" --nocapture
