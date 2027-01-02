#!/bin/bash
# Turn an already built Midulive into a .flatpak. GTK, GStreamer and the codecs
# come from the GNOME runtime, so nothing is compiled or downloaded here. Run it
# on Debian 12, which also provides the one GStreamer plugin the runtime lacks.
# Usage: flatpak.sh BINARY OUTPUT_FILE
set -euo pipefail
cd "$(dirname "$0")/.."
binary=$1 out=$2
id=dev.midu.Midulive
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# What `flatpak build-init` writes, without its demand for an installed SDK.
mkdir -p "$work/app/files" "$work/app/var/tmp"
machine=$(flatpak --default-arch)
cat > "$work/app/metadata" <<METADATA
[Application]
name=$id
runtime=org.gnome.Platform/$machine/51
sdk=org.gnome.Sdk/$machine/51
METADATA

packaging/install.sh "$binary" "$work/root"
cp -a "$work/root/usr/." "$work/app/files/"

# The capture of X11 desktops. GStreamer takes plugins built for an older 1.x.
name=gstreamer1.0-plugins-good
install -Dm644 -t "$work/app/files/lib/gstreamer-1.0" \
  "$(pkg-config --variable=pluginsdir gstreamer-1.0)/libgstximagesrc.so"
install -Dm644 -t "$work/app/files/share/licenses/$id/$name" \
  "/usr/share/doc/$name/copyright" /usr/share/common-licenses/LGPL-2.1
echo "libgstximagesrc.so comes unchanged from Debian: https://snapshot.debian.org/package/gst-plugins-good1.0/$(dpkg-query -W -f '${Version}' "$name")/" \
  > "$work/app/files/share/licenses/$id/$name/SOURCE.txt"

# Screens go through the portal and keys through the secret portal. Cameras have
# no narrower permission than every device, which also covers the GPU encoders.
# Without a Videos folder recordings go to the home folder, which is not kept
# unless it is listed here.
flatpak build-finish "$work/app" --command=midulive \
  --share=network --share=ipc \
  --socket=wayland --socket=fallback-x11 --socket=pulseaudio \
  --device=all \
  --filesystem=xdg-videos/Midulive:create --persist=Midulive

# The sandbox of the icon check does not work inside a container.
flatpak build-export --disable-sandbox \
  --timestamp="$(date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%FT%TZ)" \
  "$work/repo" "$work/app" stable
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
  "$work/repo" "$out" "$id" stable
