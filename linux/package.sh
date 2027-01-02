#!/bin/bash
# Package a release build as .deb, .rpm, .tar.gz and .flatpak in target/package.
# Build on the oldest supported distribution, Debian 12: glibc only works forwards.
# Usage: package.sh [BINARY]
set -euo pipefail
cd "$(dirname "$0")"
target=$(realpath -m "${CARGO_TARGET_DIR:-target}")
binary=$(realpath "${1:-$target/release/midulive}")
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# Both can be given when the build machine has no repository.
commit=${MIDULIVE_COMMIT:-$(git rev-parse HEAD)}
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git show -s --format=%ct "$commit")}
machine=$(uname -m)
case $machine in
  x86_64) deb=amd64 ;;
  aarch64) deb=arm64 ;;
  *) echo "Unsupported architecture: $machine" >&2; exit 1 ;;
esac
# A hyphen starts the package revision, and ~ sorts an alpha before its release.
plain=${version/-/\~}
# GitHub changes ~ in the name of a file, and SHA256SUMS would not find it.
named=${version/-/.}
out="$target/package"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

root="$work/midulive_$deb"
packaging/install.sh "$binary" "$root" /usr/share/doc/midulive
mkdir -p "$root/DEBIAN" "$work/debian"
touch "$work/debian/control"
libraries=$(cd "$work" && dpkg-shlibdeps -O "$binary" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
[ -n "$libraries" ] || { echo "dpkg-shlibdeps found no libraries" >&2; exit 1; }
cat > "$root/DEBIAN/control" <<CONTROL
Package: midulive
Version: $plain
Architecture: $deb
Maintainer: midudev <midudev@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $libraries, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-pipewire, gstreamer1.0-pulseaudio, gstreamer1.0-x, xdg-desktop-portal
Recommends: gnome-keyring | kwalletmanager | keepassxc
Section: video
Priority: optional
Homepage: https://github.com/midudev/midulive
Description: Stream and record your screen, camera and microphone
 Midulive is a native live streaming studio. Combine your screen, cameras,
 images and text in scenes, mix your microphone with the system sound, and
 stream to up to three destinations while you record. This is an alpha.
CONTROL
dpkg-deb --root-owner-group --build "$root" "$out/midulive_${named}_$deb.deb" >/dev/null

if command -v rpmbuild >/dev/null; then
  packaging/install.sh "$binary" "$work/rpm-root"
  rpmbuild --quiet -bb --target "$machine" \
    --define "_topdir $work/rpm" --define "_rpmdir $out" \
    --define "_rpmfilename %{NAME}-$named-%{RELEASE}.%{ARCH}.rpm" \
    --define "_sharedstatedir /var/lib" --define "source_date_epoch_from_changelog 0" \
    --define "app_version $plain" --define "app_release 1" \
    --define "app_root $work/rpm-root" packaging/midulive.spec
else
  echo "rpmbuild not found: no .rpm" >&2
fi

name="midulive-$version-$machine"
mkdir "$work/$name"
cp "$binary" README.md THIRD_PARTY_LICENSES.md ../LICENSE ../NOTICE.md ../TRADEMARKS.md "$work/$name/"
echo "https://github.com/midudev/midulive/tree/$commit" > "$work/$name/SOURCE.txt"
tar -C "$work" --owner=0 --group=0 --sort=name --mtime="@$SOURCE_DATE_EPOCH" -czf "$out/$name.tar.gz" "$name"

if command -v flatpak >/dev/null; then
  packaging/flatpak.sh "$binary" "$out/$name.flatpak"
else
  echo "flatpak not found: no .flatpak" >&2
fi

cd "$out"
sha256sum -- *"$named"*.deb *"$named"*.rpm "$name.tar.gz" "$name.flatpak" 2>/dev/null > SHA256SUMS || true
cat SHA256SUMS
