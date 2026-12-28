#!/usr/bin/env bash
# Build, sign and notarize both macOS versions of a release on your own Mac,
# instead of waiting for one of GitHub's. Works over ssh. See RELEASING.md.
#
#   mac-release.sh setup [certificate.p12]   once per Mac: save the signing secrets
#   mac-release.sh build v1.2.3              build and check, upload nothing
#   mac-release.sh build v1.2.3 --upload     also add the files to the draft release
#
# Without a .p12, setup exports the certificate from the login keychain. That
# shows a dialog, so run it in Terminal on the Mac's own screen, not over ssh.
#
# The secrets are in a keychain of their own, because ssh can't use the login
# keychain. The certificate is a password-protected file, because that is how
# Tauri takes it. The keychain's password is in a file only your account can
# read, so anything running as you can sign as you.

set -euo pipefail
umask 077

REPO=chrisl8/trip-viewer
TEAM_ID=TZ98575357
DIR="${TV_RELEASE_DIR:-$HOME/.trip-viewer-release}"
KC="$DIR/release.keychain-db"
KC_PASSWORD="$DIR/keychain-password"
CERT="$DIR/developer-id.p12"
OPENSSL=/usr/bin/openssl

die() { echo "mac-release: $*" >&2; exit 1; }
say() { echo "==> $*"; }

# `security -i` takes its commands on stdin, which keeps the secrets out of the
# process list.
quoted() { local s=${1//\\/\\\\}; printf '"%s"' "${s//\"/\\\"}"; }
unlock() { echo "unlock-keychain -p $(quoted "$(cat "$KC_PASSWORD")") $(quoted "$KC")" | security -i >/dev/null; }
secret() { security find-generic-password -s trip-viewer-release -a "$1" -w "$KC"; }
save_secret() {
  echo "add-generic-password -U -s trip-viewer-release -a $1 -w $(quoted "$2") $(quoted "$KC")" | security -i >/dev/null
  [ "$(secret "$1")" = "$2" ] || die "$1 wasn't saved correctly"
}
ask_secret() { # variable, prompt
  local value
  read -rs -p "$2: " value; echo
  value=$(printf '%s' "$value" | tr -d '[:cntrl:]') # pasting can add a stray Enter
  [ -n "$value" ] || die "nothing entered"
  printf -v "$1" '%s' "$value"
}

# Copy just the Developer ID identity out of $1, which may hold others too.
extract_developer_id() { # source .p12, work folder; passwords in P12_IN, P12_OUT
  local cert key pub
  "$OPENSSL" pkcs12 -in "$1" -passin env:P12_IN -nodes -out "$2/all.pem" 2>"$2/err" ||
    die "can't open the certificate: $(tail -1 "$2/err")"
  awk -v d="$2" '
    /^-----BEGIN CERTIFICATE/ { f = d "/cert-" ++c }
    /^-----BEGIN .*PRIVATE KEY/ { f = d "/key-" ++k }
    f { print > f }
    /^-----END/ { close(f); f = "" }' "$2/all.pem"
  for cert in "$2"/cert-*; do
    "$OPENSSL" x509 -in "$cert" -noout -subject | grep -q "Developer ID Application" || continue
    "$OPENSSL" x509 -in "$cert" -noout -checkend 0 >/dev/null || continue
    pub=$("$OPENSSL" x509 -in "$cert" -noout -pubkey)
    for key in "$2"/key-*; do
      [ "$("$OPENSSL" pkey -in "$key" -pubout 2>/dev/null)" = "$pub" ] || continue
      "$OPENSSL" pkcs12 -export -in "$cert" -inkey "$key" -passout env:P12_OUT -out "$2/developer-id.p12"
      "$OPENSSL" x509 -in "$cert" -noout -enddate | sed 's/notAfter=/    Certificate expires: /'
      return
    done
  done
  die "no valid Developer ID Application certificate with its private key in there"
}

setup() {
  local source="${1:-}" apple_id apple_password update_key update_password
  [ -z "$source" ] || [ -f "$source" ] || die "no such file: $source"
  mkdir -p "$DIR"; chmod 700 "$DIR"
  TMP=$(mktemp -d "$DIR/setup.XXXXXX")
  trap 'rm -rf "$TMP"; [ -n "${SETUP_DONE:-}" ] || echo "SETUP DID NOT FINISH. Fix the problem above and run it again." >&2' EXIT

  if [ -n "$source" ]; then
    ask_secret P12_IN "Password of $(basename "$source")"
  else
    say "Exporting the certificate. If macOS asks, enter your Mac password and click Allow."
    P12_IN=$("$OPENSSL" rand -hex 24); source="$TMP/login.p12"
    security export -k "$HOME/Library/Keychains/login.keychain-db" -t identities \
      -f pkcs12 -P "$P12_IN" -o "$source" || die "the export failed; run this in Terminal on the Mac's own screen"
  fi
  P12_OUT=$("$OPENSSL" rand -hex 24)
  export P12_IN P12_OUT
  extract_developer_id "$source" "$TMP"

  read -r -p "Apple ID (email): " apple_id
  apple_id=$(printf '%s' "$apple_id" | tr -d '[:cntrl:][:space:]')
  [ -n "$apple_id" ] || die "nothing entered"
  ask_secret apple_password "App-specific password for that Apple ID"
  say "Checking that with Apple"
  xcrun notarytool history --apple-id "$apple_id" --password "$apple_password" --team-id "$TEAM_ID" >/dev/null ||
    die "Apple didn't accept that Apple ID and app-specific password"
  ask_secret update_key "TAURI_SIGNING_PRIVATE_KEY (one long line)"
  printf '%s' "$update_key" | base64 -d 2>/dev/null | grep -q "secret key" || die "that isn't the updater's private key"
  ask_secret update_password "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"

  # Everything was entered, so replace what an earlier setup saved.
  rm -f "$KC" "$CERT"
  "$OPENSSL" rand -hex 24 > "$KC_PASSWORD"
  echo "create-keychain -p $(quoted "$(cat "$KC_PASSWORD")") $(quoted "$KC")" | security -i >/dev/null
  unlock
  security set-keychain-settings "$KC" # don't lock it halfway through a build
  save_secret cert-password "$P12_OUT"
  save_secret apple-id "$apple_id"
  save_secret apple-password "$apple_password"
  save_secret update-key "$update_key"
  save_secret update-password "$update_password"
  mv "$TMP/developer-id.p12" "$CERT"
  SETUP_DONE=1
  say "SETUP FINISHED. Saved in $DIR. Next: mac-release.sh build <tag>"
}

# Both Mac entries for latest.json, in the form tauri-action writes them.
add_to_latest_json() { # latest.json, tag, folder with the files
  node - "$@" <<'JS'
const fs = require("fs");
const [file, tag, dir] = process.argv.slice(2);
const latest = JSON.parse(fs.readFileSync(file, "utf8"));
if (`v${latest.version}` !== tag) throw new Error(`latest.json is for ${latest.version}, not ${tag}`);
for (const arch of ["aarch64", "x64"]) {
  const name = `Trip.Viewer_${arch}.app.tar.gz`;
  const entry = {
    signature: fs.readFileSync(`${dir}/${name}.sig`, "utf8"),
    url: `https://github.com/chrisl8/trip-viewer/releases/download/${tag}/${name}`,
  };
  const key = `darwin-${arch === "x64" ? "x86_64" : arch}`;
  latest.platforms[key] = entry;
  latest.platforms[`${key}-app`] = entry;
}
fs.writeFileSync(file, JSON.stringify(latest, null, 2));
JS
}

# GitHub's builds each rewrite latest.json, so ours has to come after theirs.
wait_for_github() { # tag, work folder
  local i
  for i in $(seq 1 90); do
    if [ "$(gh release view "$1" -R "$REPO" --json isDraft --jq .isDraft 2>/dev/null)" = false ]; then
      die "$1 is already published; not changing it"
    fi
    if gh release download "$1" -R "$REPO" -p latest.json -D "$2" --clobber 2>/dev/null &&
      grep -q '"windows-x86_64"' "$2/latest.json" && grep -q '"linux-x86_64"' "$2/latest.json"; then
      return
    fi
    [ "$i" != 1 ] || say "Waiting for GitHub's Windows and Linux builds"
    sleep 60
  done
  die "GitHub's builds still aren't in the draft. The Mac files are ready; run this again later"
}

build() {
  local tag="${1:-}" upload="${2:-}" version target arch src out bundle app
  [[ "$tag" == v[0-9]* ]] || die "usage: mac-release.sh build v1.2.3 [--upload]"
  [ -z "$upload" ] || [ "$upload" = --upload ] || die "unknown option: $upload"
  version=${tag#v}
  export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
  if [ "$upload" = --upload ]; then gh auth status >/dev/null || die "gh isn't logged in"; fi
  [ -f "$CERT" ] || die "run 'mac-release.sh setup' first"
  unlock

  src="$DIR/build"; out="$DIR/$tag"
  rm -rf "$src" "$out"; mkdir -p "$out"
  git -c advice.detachedHead=false clone -q --depth 1 --branch "$tag" "https://github.com/$REPO.git" "$src"
  cd "$src"
  [ "$(node -p 'require("./package.json").version')" = "$version" ] || die "$tag has a different version in package.json"
  say "Building $tag ($(git rev-parse --short HEAD))"
  npm ci --silent
  # Compile first, so that no dependency's build script sees the secrets.
  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    npm run tauri build -- --no-bundle --target "$target"
  done

  TAURI_SIGNING_PRIVATE_KEY=$(secret update-key)
  TAURI_SIGNING_PRIVATE_KEY_PASSWORD=$(secret update-password)
  export TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  bash scripts/check-signing-key.sh
  APPLE_CERTIFICATE=$(base64 -i "$CERT")
  APPLE_CERTIFICATE_PASSWORD=$(secret cert-password)
  APPLE_ID=$(secret apple-id)
  APPLE_PASSWORD=$(secret apple-password)
  export APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID="$TEAM_ID"
  export CI=true # the .dmg's window can't be arranged without a desktop

  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    arch=${target%%-*}; [ "$arch" = aarch64 ] || arch=x64
    say "Signing and notarizing $arch"
    npm run tauri bundle -- --target "$target"
    bundle="src-tauri/target/$target/release/bundle"; app="$bundle/macos/Trip Viewer.app"
    codesign --verify --deep --strict "$app"
    spctl -a -t exec "$app"
    xcrun stapler validate -q "$app"
    # The names GitHub gave these files when it built them.
    cp "$bundle/dmg/Trip Viewer_${version}_$arch.dmg" "$out/Trip.Viewer_${version}_$arch.dmg"
    cp "$app.tar.gz" "$out/Trip.Viewer_$arch.app.tar.gz"
    cp "$app.tar.gz.sig" "$out/Trip.Viewer_$arch.app.tar.gz.sig"
    bash scripts/verify-updater.sh "$out/Trip.Viewer_$arch.app.tar.gz"
  done
  cd "$DIR"; rm -rf "$src"
  say "Both versions are signed, notarized and checked: $out"
  [ "$upload" = --upload ] || return 0

  wait_for_github "$tag" "$out"
  add_to_latest_json "$out/latest.json" "$tag" "$out"
  gh release upload "$tag" -R "$REPO" --clobber "$out"/Trip.Viewer_*
  gh release upload "$tag" -R "$REPO" --clobber "$out/latest.json"
  say "Added to the draft: $tag"
}

case "${1:-}" in
  setup) setup "${2:-}" ;;
  build) build "${2:-}" "${3:-}" ;;
  *) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
