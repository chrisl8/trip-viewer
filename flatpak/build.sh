#!/usr/bin/env bash
# Build trip-viewer_<version>_x86_64.flatpak into the given folder.
# Usage: flatpak/build.sh [output-dir]     (default: flatpak/out)
#
# Uses the Node and Rust already on this machine; Rust compiles inside the
# GNOME SDK, so the app links against the libraries it will run with. Needs:
#   flatpak install --user flathub org.gnome.Sdk//51 org.gnome.Platform//51
set -euo pipefail

app_id=io.github.chrisl8.trip_viewer
runtime_version=51
repo=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$repo/flatpak/out}
mkdir -p "$out"
out=$(cd "$out" && pwd)
version=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$repo/package.json")
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
target=$out/target
rust_bin=$(dirname "$(cd "$repo/src-tauri" && rustup which cargo)")

(cd "$repo" && npm run build)

flatpak run --devel --share=network \
  --filesystem="$repo" --filesystem="$out" \
  --filesystem="$cargo_home" --filesystem="$rustup_home" \
  --env=CARGO_HOME="$cargo_home" --env=RUSTUP_HOME="$rustup_home" \
  --env=CARGO_TARGET_DIR="$target" \
  --command=bash "org.gnome.Sdk//$runtime_version" -c '
    set -e
    export PATH="$1:$PATH"
    cd "$2/src-tauri"
    cargo build --release --locked --features tauri/custom-protocol
  ' build "$rust_bin" "$repo"

app=$out/app
rm -rf "$app" "$out/repo"
flatpak build-init "$app" "$app_id" org.gnome.Sdk org.gnome.Platform "$runtime_version"
install -Dm755 "$target/release/tripviewer" "$app/files/bin/tripviewer"
install -Dm644 "$repo/flatpak/$app_id.desktop" "$app/files/share/applications/$app_id.desktop"
install -Dm644 "$repo/src-tauri/icons/128x128.png" \
  "$app/files/share/icons/hicolor/128x128/apps/$app_id.png"
install -Dm644 "$repo/flatpak/fonts.conf" "$app/files/etc/fonts/local.conf"

# Files: libraries and SD cards can be anywhere in home or on another drive,
# and imports have to write to both.
# Network: map tiles, the update check and the local video server.
# FileManager1: "show in folder". The opener plugin's fallback for sandboxes
# is broken (2.5.3 swaps the portal's service and interface names).
flatpak build-finish "$app" --command=tripviewer \
  --share=network --share=ipc \
  --socket=wayland --socket=fallback-x11 --socket=pulseaudio --device=dri \
  --filesystem=home --filesystem=/mnt --filesystem=/media --filesystem=/run/media \
  --talk-name=org.freedesktop.FileManager1

flatpak build-export "$out/repo" "$app"
bundle=$out/trip-viewer_${version}_x86_64.flatpak
flatpak build-bundle "$out/repo" "$bundle" "$app_id" \
  --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo
echo "Built $bundle"
