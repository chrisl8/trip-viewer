#!/usr/bin/env bash
# Run the macOS checks on your own Mac instead of waiting for one of GitHub's.
# See RELEASING.md. The steps match the Rust job in .github/workflows/ci.yml.
#
#   bash scripts/mac-test.sh [ref]                       on the Mac
#   ssh <mac> bash -s -- [ref] < scripts/mac-test.sh     from another computer
#
# The ref is anything GitHub has: a branch, a tag, a full commit hash, or
# refs/pull/<number>/merge for a pull request. The default is main.
#
# This runs the ref's code as you, on the Mac that holds the signing secrets,
# so read a stranger's pull request before testing it.

set -euo pipefail

REPO=chrisl8/trip-viewer
MANIFEST=src-tauri/Cargo.toml
RESULTS=()
FAILED=0

say() { echo "==> $*"; }

# Later checks still run after one fails, as they do on GitHub.
check() { # name, command...
  local name=$1 start=$SECONDS result=passed
  shift
  say "$name"
  "$@" || { result=FAILED; FAILED=1; }
  RESULTS+=("$result  $name ($((SECONDS - start)) s)")
}

main() {
  local ref="${1:-main}"
  [ "$(uname)" = Darwin ] || { echo "mac-test: run this on a Mac, or over ssh as shown at the top of the script" >&2; exit 2; }
  export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

  TMP=$(mktemp -d "${TMPDIR:-/tmp}/trip-viewer-test.XXXXXX")
  trap 'rm -rf "$TMP"' EXIT
  cd "$TMP"
  git init -q
  git fetch -q --depth 1 "https://github.com/$REPO.git" "$ref"
  git -c advice.detachedHead=false checkout -q FETCH_HEAD
  # A folder of its own, whatever the Mac's cargo settings say.
  export CARGO_TARGET_DIR="$TMP/target"
  say "Testing $ref: $(git log -1 --format='%h %s')"
  say "macOS $(sw_vers -productVersion) $(uname -m), $(rustc --version), node $(node --version)"

  npm ci --silent
  # Tauri embeds dist/ at compile time, so this has to come before cargo.
  npm run build

  check "Clippy" cargo clippy --locked --manifest-path "$MANIFEST" -- -W clippy::all -D warnings
  check "Tests" cargo test --locked --manifest-path "$MANIFEST"
  check "Intel Mac target compiles" cargo check --locked --manifest-path "$MANIFEST" --target x86_64-apple-darwin

  say "Results for $ref"
  printf '    %s\n' "${RESULTS[@]}"
  if [ "$FAILED" = 0 ]; then say "ALL MAC CHECKS PASSED"; else say "MAC CHECKS FAILED"; fi
  exit "$FAILED"
}

# Over ssh the script itself is stdin, so keep the commands from reading it.
main "$@" </dev/null
