# Package a binary that package.sh has already built. Fedora without RPM Fusion
# has OpenH264 in place of x264; the application uses whichever it finds.
%global debug_package %{nil}
%global _build_id_links none

Name:           midulive
Version:        %{app_version}
Release:        %{app_release}
Summary:        Stream and record your screen, camera and microphone
License:        GPL-3.0-only
URL:            https://github.com/midudev/midulive
Requires:       gstreamer1-plugins-base
Requires:       gstreamer1-plugins-good
Requires:       gstreamer1-plugins-bad-free
Requires:       pipewire-gstreamer
Requires:       xdg-desktop-portal
Requires:       (gstreamer1-plugin-openh264 or gstreamer1-plugins-ugly)
Recommends:     gnome-keyring

%description
Midulive is a native live streaming studio. Combine your screen, cameras,
images and text in scenes, mix your microphone with the system sound, and
stream to up to three destinations while you record. This is an alpha.

%install
cp -a %{app_root}/. %{buildroot}/

%files
/usr/bin/midulive
/usr/share/applications/dev.midu.Midulive.desktop
/usr/share/icons/hicolor/256x256/apps/dev.midu.Midulive.png
/usr/share/metainfo/dev.midu.Midulive.metainfo.xml
%doc /usr/share/doc/midulive
%license /usr/share/licenses/midulive
