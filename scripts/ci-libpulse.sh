#!/usr/bin/env bash
# Replace Ubuntu 22.04's PulseAudio library with a newer one, before building an
# AppImage, which carries the library along. Used by release.yml and
# build-appimage.sh. Takes about half a minute.
#
# The cameras take their time from the sound output. With Ubuntu's 15.99 on a
# computer with PipeWire, the first video after a launch stood still for as long
# as the user had waited before clicking Play. `start playing` in
# playback-test.py checks that.

set -euo pipefail

VERSION=17.0
SHA256=053794d6671a3e397d849e478a80b82a63cb9d8ca296bd35b73317bb5ceb87b5
LIB=lib/x86_64-linux-gnu

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
sudo apt-get install -y meson ninja-build m4 xz-utils \
  libsndfile1-dev libdbus-1-dev libasyncns-dev libxcb1-dev libsystemd-dev
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --max-time 120 -o pulseaudio.tar.xz \
  "https://www.freedesktop.org/software/pulseaudio/releases/pulseaudio-$VERSION.tar.xz"
echo "$SHA256  pulseaudio.tar.xz" | sha256sum --check
tar -xf pulseaudio.tar.xz
meson setup build "pulseaudio-$VERSION" --prefix=/usr --libdir="$LIB" --buildtype=release \
  -Ddaemon=false -Dtests=false -Ddoxygen=false -Dman=false -Dx11=disabled -Dglib=disabled
ninja -C build
sudo ninja -C build install
sudo ldconfig

# Otherwise the AppImage would silently get the old one.
ldd "/usr/$LIB/libpulse.so.0" | grep "libpulsecommon-$VERSION.so => /"
