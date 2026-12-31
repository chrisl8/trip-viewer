#!/usr/bin/env bash
# Install what Tauri needs to build on GitHub's Ubuntu machines. Used by ci.yml
# and release.yml. Normally takes about a minute.
#
# Ubuntu's package servers sometimes stall, which once held up a job for 20
# minutes. So downloads get a time limit and are tried again, continuing where
# they stopped. Installing has no limit, because stopping it halfway would
# leave broken packages.

set -euo pipefail

PACKAGES=(
  libwebkit2gtk-4.1-dev
  build-essential
  pkg-config
  libssl-dev
  libayatana-appindicator3-dev
  librsvg2-dev
  libxdo-dev
  file
  gstreamer1.0-libav
  gstreamer1.0-plugins-good
  gstreamer1.0-plugins-bad
  gstreamer1.0-plugins-ugly
)
TRIES=4

retry() { # seconds, command...
  local limit=$1 try
  shift
  for ((try = 1; try <= TRIES; try++)); do
    if sudo timeout --kill-after=10 "$limit" "$@"; then return; fi
    echo "::warning::Try $try of $TRIES failed or took over $limit seconds: $*"
    sleep 5
  done
  echo "::error::Gave up after $TRIES tries: $*"
  return 1
}

# Without Error-Mode=any, a failed update counts as a success.
retry 90 apt-get update -o APT::Update::Error-Mode=any -o Acquire::http::Timeout=20
retry 150 apt-get install -y --download-only -o Acquire::http::Timeout=20 "${PACKAGES[@]}"
sudo apt-get install -y "${PACKAGES[@]}"
