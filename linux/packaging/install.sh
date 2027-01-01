#!/bin/bash
# Lay out an already built Midulive under a root folder.
# Usage: install.sh BINARY ROOT [LICENSE_FOLDER]
set -euo pipefail
cd "$(dirname "$0")/.."
binary=$1 root=$2 licenses=${3:-/usr/share/licenses/midulive}
id=dev.midu.Midulive
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
day=$(date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%F)
install -Dm755 "$binary" "$root/usr/bin/midulive"
install -Dm644 "packaging/$id.desktop" -t "$root/usr/share/applications"
install -Dm644 ../docs/icon.png "$root/usr/share/icons/hicolor/256x256/apps/$id.png"
install -d "$root/usr/share/metainfo"
sed "s/@VERSION@/${version/-/\~}/; s/@DATE@/$day/" "packaging/$id.metainfo.xml" \
  > "$root/usr/share/metainfo/$id.metainfo.xml"
chmod 644 "$root/usr/share/metainfo/$id.metainfo.xml"
install -Dm644 README.md -t "$root/usr/share/doc/midulive"
install -Dm644 ../LICENSE ../NOTICE.md ../TRADEMARKS.md THIRD_PARTY_LICENSES.md -t "$root$licenses"
