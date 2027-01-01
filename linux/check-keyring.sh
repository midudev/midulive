#!/bin/bash
# Store, replace and delete a fake key in a throwaway keyring.
# Usage: check-keyring.sh TEST_BINARY
set -euo pipefail
binary=$(realpath "$1")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME="$work" XDG_DATA_HOME="$work/data" XDG_RUNTIME_DIR="$work/run" MIDULIVE_TEST_DEVICES=1
mkdir -m 700 "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME"
timeout 60s dbus-run-session -- bash -c '
  printf "test-only" | gnome-keyring-daemon --unlock --components=secrets >/dev/null
  "$0" --ignored a_disposable_keyring --nocapture' "$binary"
