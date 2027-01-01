#!/usr/bin/env bash
# Build the AppImage of this checkout as GitHub builds it for a release, in a
# container with Ubuntu 22.04, to test it before tagging anything. An AppImage
# built on another system brings that system's libraries, so it isn't the same.
# Usage: scripts/build-appimage.sh     (needs podman; the first time takes longer)
#
# It isn't signed, so it can't be used as an update.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
image=trip-viewer-appimage
target=src-tauri/target/appimage
node=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
mkdir -p "$repo/$target"

podman build -q -t "$image" -v "$repo/scripts:/scripts:ro" -f - "$repo/scripts" <<'IMAGE'
FROM docker.io/library/ubuntu:22.04
ENV DEBIAN_FRONTEND=noninteractive
# What GitHub's machines have already.
RUN apt-get update && apt-get install -y sudo curl wget git ca-certificates xdg-utils desktop-file-utils patchelf
RUN bash /scripts/ci-linux-deps.sh
RUN bash /scripts/ci-libpulse.sh
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
IMAGE

rm -rf "${repo:?}/$target/release/bundle"
# Containers have no FUSE, which the packing tools would use to start.
podman run --rm -v "$repo:/src" -v "$node:/node:ro" -v trip-viewer-appimage-cache:/root/.cache \
  -e APPIMAGE_EXTRACT_AND_RUN=1 -e CARGO_TARGET_DIR="/src/$target" -w /src "$image" \
  bash -c 'export PATH=/node/bin:$HOME/.cargo/bin:$PATH
    npx tauri build --verbose --bundles appimage --config "{\"bundle\":{\"createUpdaterArtifacts\":false}}"'
echo "Built $(ls "$repo/$target"/release/bundle/appimage/*.AppImage)"
