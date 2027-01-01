#!/usr/bin/env bash
# Build throwaway SD cards and archives from the maintainer's private test
# footage, and run the app against them without touching real data. Linux only.
#
#   bash scripts/test-data.sh list
#   bash scripts/test-data.sh card    <name> <set>... [--damaged] [--image]
#   bash scripts/test-data.sh archive <name> [<set>...] [--processed|--partial]
#                                     [--no-originals] [--damaged]
#   bash scripts/test-data.sh app     <archive> [--card <name>[:ro]]...
#                                     [--limit <size>] [--own-settings]
#                                     [-- command...]
#   bash scripts/test-data.sh clean   <name>|--all
#   bash scripts/test-data.sh verify
#   bash scripts/test-data.sh generate
#
# card      A folder laid out like a real card. `app --card` shows it to the app
#           as a mounted card. --image makes a real exFAT disk image and mounts
#           it instead, which may ask for your password on the desktop.
# archive   --processed adds the finished database and timelapses, --partial
#           leaves out the 60x ones, and --no-originals leaves out the clips.
#           Only the event-day, long-drive and short-merge sets can use these.
# app       Runs `npm run tauri dev`, or the command after `--`, in a sandbox:
#           its own settings and trash, only the given cards, real archives
#           hidden and the master footage read-only. --limit starts with an
#           empty archive on a disk of that size (kept in RAM, lost on exit).
#           --own-settings leaves the app's settings as the app saved them, so
#           at first there are none, and it opens no archive by itself.
# generate  Rebuilds the made-up clips for cameras we have no footage from.
#
# Cards and archives share disk space with the footage until they change.
# The footage shows where people drive: never commit or publish it.
# TRIPVIEWER_TEST_DATA overrides the location.

set -euo pipefail

ROOT=$(realpath -m "${TRIPVIEWER_TEST_DATA:-/mnt/storage/tripviewer-test-data}")
MASTER=$ROOT/master
WORK=$ROOT/work
REPO=$(cd "$(dirname "$0")/.." && pwd)
SETTINGS=${XDG_DATA_HOME:-$HOME/.local/share}/com.tripviewer.app/settings.json
CONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/com.tripviewer.app
ME=$(id -un)

die() { echo "test-data: $*" >&2; exit 1; }
usage() { sed -n '2,/^$/s/^# \{0,1\}//p' "$0"; exit "${1:-0}"; }

# Names become folder names that `clean` deletes, so keep them plain.
check_name() {
  [[ $1 =~ ^[A-Za-z0-9][A-Za-z0-9_-]*$ ]] || die "bad name '$1': use letters, digits, - and _"
}

set_dir() { # set name
  local kind
  check_name "$1"
  for kind in wolfbox users generated; do
    [[ -d $MASTER/$kind/$1 ]] && { echo "$MASTER/$kind/$1"; return; }
  done
  die "no set called '$1'. Run: bash scripts/test-data.sh list"
}

# The master is read-only, so copies have to be made writable.
copy() { cp -a --reflink=auto --no-preserve=mode "$@"; }

list() {
  local kind d
  for kind in wolfbox users generated; do
    for d in "$MASTER/$kind"/*/; do
      [[ -d $d ]] || continue
      printf '%-10s %-24s %5s files  %s\n' "$kind" "$(basename "$d")" \
        "$(find "$d" -type f | wc -l)" "$(du -sh --apparent-size "$d" | cut -f1)"
    done
  done
  for kind in cards archives; do
    for d in "$WORK/$kind"/*/; do
      [[ -d $d ]] && printf '%-10s %s\n' "$kind" "$(basename "$d")"
    done
  done
  return 0
}

# Clips that should show up as problems, never as a crash.
add_damaged() { # target folder, any good clip
  head -c 5000000 "$2" >"$1/2020_01_01_120000_00_F.MP4"
  : >"$1/2020_01_01_120300_00_F.MP4"
  head -c 100000 /dev/urandom >"$1/2020_01_01_120600_00_F.MP4"
  copy "$2" "$1/holiday-video.MP4"
}

fill_wolfbox_card() { # card, set folder
  local f name dir
  for f in "$2"/*; do
    name=${f##*/}
    case $name in
      *_F.*) dir=front ;; *_R.*) dir=rear ;; *_I.*) dir=extra ;; *) die "unexpected file $f" ;;
    esac
    case $name in
      *.JPG) dir+=_photo ;; *_02_?.MP4) dir+=_emer ;; *) dir+=_norm ;;
    esac
    copy "$f" "$1/$dir/"
  done
}

fill_card() { # card, set...
  local card=$1 s src cam kind i
  shift
  for s in "$@"; do
    src=$(set_dir "$s")
    case $src in
      "$MASTER"/wolfbox/*)
        for cam in front rear extra; do
          for kind in norm emer photo; do mkdir -p "$card/${cam}_$kind"; done
          # The camera makes these itself. An import must leave them alone.
          for i in $(seq 0 99); do : >"$card/${cam}_photo/.PreAllocFile_$i"; done
        done
        fill_wolfbox_card "$card" "$src"
        ;;
      */thinkware-u3000-pro)
        mkdir -p "$card"/{cont_rec,driveinfo,evt_rec,incabin_rec,manual_rec,motion_timelapse_rec,parking_rec,SETTING,sos_rec}
        copy "$src"/. "$card/cont_rec/"
        ;;
      *) copy "$src"/. "$card/" ;;
    esac
  done
}

make_card() {
  local name=${1:-} damaged='' image='' sets=() s good card bytes img loop
  check_name "$name"; shift
  while (($#)); do
    case $1 in
      --damaged) damaged=1 ;; --image) image=1 ;; -*) die "unknown option $1" ;; *) sets+=("$1") ;;
    esac
    shift
  done
  ((${#sets[@]})) || die "which sets should be on the card?"
  for s in "${sets[@]}"; do set_dir "$s" >/dev/null; done
  card=$WORK/cards/$name
  [[ ! -e $card && ! -e $card.img ]] || die "card '$name' exists; clean it first"

  if [[ $image ]]; then
    ((${#name} <= 11)) || die "exFAT labels hold 11 characters at most"
    bytes=1000000000
    for s in "${sets[@]}"; do bytes=$((bytes + $(du -sb "$(set_dir "$s")" | cut -f1) * 102 / 100)); done
    img=$card.img
    mkdir -p "$WORK/cards"
    truncate -s "$bytes" "$img"
    mkfs.exfat -q -L "$name" "$img"
    loop=$(udisksctl loop-setup -f "$img" | grep -o '/dev/loop[0-9]*') ||
      { rm -f "$img"; die "couldn't attach the image; run this from a desktop terminal"; }
    udisksctl mount -b "$loop"
    card=$(findmnt -no TARGET "$loop") || die "the image didn't mount"
  else
    mkdir -p "$card"
  fi

  fill_card "$card" "${sets[@]}"
  if [[ $damaged ]]; then
    good=$(find "$MASTER/wolfbox/short-merge" -name '*_I.MP4' | sort | head -1)
    [[ -d $card/front_norm ]] || die "--damaged needs a wolfbox set"
    add_damaged "$card/front_norm" "$good"
  fi
  echo "$card"
}

make_archive() {
  local name=${1:-} db='' partial='' originals=1 damaged='' sets=() s src a f id set keep good
  check_name "$name"; shift
  while (($#)); do
    case $1 in
      --processed) db=1 ;; --partial) db=1 partial=1 ;; --no-originals) originals='' ;;
      --damaged) damaged=1 ;; -*) die "unknown option $1" ;; *) sets+=("$1") ;;
    esac
    shift
  done
  [[ $originals || $db ]] || die "--no-originals needs --processed or --partial"
  for s in "${sets[@]}"; do
    set_dir "$s" >/dev/null
    [[ ! $db ]] || grep -q "|$s\$" "$MASTER/processed/trips.txt" || die "set '$s' has no processed version"
  done
  [[ ! $db ]] || ((${#sets[@]})) || die "which sets should be in the archive?"
  a=$WORK/archives/$name
  [[ ! -e $a ]] || die "archive '$name' exists; clean it first"
  # A subvolume, if possible, because GLib only looks for a trash folder where
  # another file system starts. A Flatpak's deletes use GLib (see run_app).
  mkdir -p "$WORK/archives"
  btrfs subvolume create "$a" &>/dev/null || mkdir "$a"
  mkdir -p "$a"/{Videos,Photos}

  if [[ $originals ]]; then
    for s in "${sets[@]}"; do
      src=$(set_dir "$s")
      if [[ $s == photos ]]; then copy "$src"/. "$a/Photos/"; else copy "$src"/. "$a/Videos/"; fi
    done
  fi

  if [[ $db ]]; then
    mkdir -p "$a"/{Timelapses,.tripviewer}
    copy "$MASTER/processed/tripviewer.db" "$a/.tripviewer/"
    keep="''"
    while IFS='|' read -r id set; do
      for s in "${sets[@]}"; do [[ $s != "$set" ]] || keep+=",'$id'"; done
    done <"$MASTER/processed/trips.txt"
    sqlite3 "$a/.tripviewer/tripviewer.db" "
      BEGIN;
      DELETE FROM tags WHERE trip_id NOT IN ($keep)
        OR segment_id IN (SELECT id FROM segments WHERE trip_id NOT IN ($keep));
      DELETE FROM scan_runs WHERE segment_id IN (SELECT id FROM segments WHERE trip_id NOT IN ($keep));
      DELETE FROM segments WHERE trip_id NOT IN ($keep);
      DELETE FROM timelapse_jobs WHERE trip_id NOT IN ($keep) ${partial:+OR tier = '60x'};
      DELETE FROM trip_gps WHERE trip_id NOT IN ($keep);
      DELETE FROM trips WHERE id NOT IN ($keep);
      COMMIT;"
    sqlite3 "$a/.tripviewer/tripviewer.db" "SELECT output_path FROM timelapse_jobs WHERE output_path IS NOT NULL" |
      while read -r f; do copy "$MASTER/processed/$f" "$a/Timelapses/"; done
  fi

  if [[ $damaged ]]; then
    good=$(find "$MASTER/wolfbox/short-merge" -name '*_I.MP4' | sort | head -1)
    add_damaged "$a/Videos" "$good"
  fi
  echo "$a"
}

run_app() {
  local name=${1:-} cards=() limit='' own='' a profile c src mode real mount root box=()
  check_name "$name"; shift
  while (($#)); do
    case $1 in
      --card) cards+=("${2:?--card needs a name}"); shift ;;
      --limit) limit=$(numfmt --from=iec "${2:?--limit needs a size}"); shift ;;
      --own-settings) own=1 ;;
      --) shift; break ;;
      *) die "unknown option $1" ;;
    esac
    shift
  done
  (($#)) || set -- npm run tauri dev
  a=$WORK/archives/$name profile=$WORK/profiles/$name

  # /run/media is replaced, so the app can't see a real card that's plugged in.
  box=(--dev-bind / / --ro-bind "$MASTER" "$MASTER" --tmpfs /run/media)
  for c in "${cards[@]}"; do
    mode=--bind
    [[ $c != *:ro ]] || { mode=--ro-bind; c=${c%:ro}; }
    check_name "$c"
    src=$WORK/cards/$c
    if [[ -e $src.img ]]; then
      src=$(losetup -nO NAME -j "$src.img")
      src=$(findmnt -no TARGET "${src:?card $c is not attached}") || die "card '$c' is not mounted"
    fi
    [[ -d $src ]] || die "no card called '$c'"
    box+=("$mode" "$src" "/run/media/$ME/$c")
  done
  if [[ $limit ]]; then
    [[ ! -e $a ]] || die "archive '$name' exists; --limit needs a new name"
    mkdir -p "$a"
    box+=(--size "$limit" --tmpfs "$a")
  else
    [[ -d $a ]] || die "no archive called '$name'"
    # As a drive of its own, it gets its own trash. Deleted test files would
    # otherwise land in the real one.
    box+=(--bind "$a" "$a")
  fi
  mkdir -p "$profile"/{data/com.tripviewer.app,cache,config}
  # GLib doesn't trash on such a mount without this mark.
  if [[ -d /run/mount && ! $limit ]]; then
    read -r mount root < <(findmnt -nro TARGET,FSROOT -T "$a")
    echo "SRC=$(findmnt -nvo SOURCE -T "$a") TARGET=$a ROOT=${root%/}${a#"${mount%/}"} OPTS=x-gvfs-trash" \
      >"$profile/utab"
    box+=(--tmpfs /run/mount --ro-bind "$profile/utab" /run/mount/utab)
  fi
  # The app saves its window size here. Only this folder is replaced, so the
  # desktop's own settings still apply.
  mkdir -p "$CONFIG"
  box+=(--bind "$profile/config" "$CONFIG")
  while IFS= read -r real; do
    [[ ! -d $real ]] || box+=(--tmpfs "$real")
  done < <(python3 -I - "$SETTINGS" "$profile/data/com.tripviewer.app/settings.json" "$a" "$own" <<'PY'
import json, sys
def load(path):
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        return {}
real, test = load(sys.argv[1]), load(sys.argv[2])
test.setdefault("schema_version", 1)
# Timelapses stay off until the app has checked an ffmpeg, so reuse that result.
for key in ("ffmpeg_path", "ffmpeg_version", "nvenc_hevc"):
    if test.get(key) is None:
        test[key] = real.get(key)
test["last_archive"] = sys.argv[3]
if not sys.argv[4]:
    with open(sys.argv[2], "w") as f:
        json.dump(test, f, indent=2)
for path in {real.get("last_archive"), *(r["path"] for r in real.get("recent_archives", []))}:
    if path:
        print(path)
PY
  )
  cd "$REPO"
  local status=0
  bwrap "${box[@]}" --die-with-parent \
    --setenv XDG_DATA_HOME "$profile/data" --setenv XDG_CACHE_HOME "$profile/cache" \
    --setenv USER "$ME" -- "$@" || status=$?
  [[ ! $limit ]] || rm -rf "$a" "$profile"
  return "$status"
}

clean_one() { # name
  local img=$WORK/cards/$1.img loop
  check_name "$1"
  if [[ -e $img ]]; then
    loop=$(losetup -nO NAME -j "$img")
    if [[ $loop ]]; then
      ! findmnt "$loop" >/dev/null || udisksctl unmount -b "$loop"
      udisksctl loop-delete -b "$loop"
    fi
  fi
  rm -rf "$img" "$WORK/cards/$1" "$WORK/archives/$1" "$WORK/profiles/$1"
}

clean() {
  local f
  (($# == 1)) || die "clean what? Give a name, or --all"
  [[ $1 == --all ]] || { clean_one "$1"; return; }
  for f in "$WORK"/{cards,archives,profiles}/*; do
    [[ ! -e $f ]] || { f=${f##*/}; clean_one "${f%.img}"; }
  done
}

verify() {
  local tmp rc=0
  cd "$MASTER"
  tmp=$(mktemp -d)
  split -n r/8 "$ROOT/SHA256SUMS" "$tmp/part."
  printf '%s\0' "$tmp"/part.* | xargs -0 -P 8 -n 1 sha256sum --quiet -c || rc=1
  rm -rf "$tmp"
  ((rc == 0)) || die "some footage changed"
  echo "all $(wc -l <"$ROOT/SHA256SUMS") files match"
}

# A 20-second clip whose picture shows its own running time, to check syncing.
clip() { # file, hue
  mkdir -p "$(dirname "$1")"
  ffmpeg -nostdin -v error -n -f lavfi -i "testsrc2=s=640x360:r=30:d=20,hue=h=$2" \
    -f lavfi -i "sine=f=$((300 + $2)):d=20" -c:v libx265 -preset ultrafast \
    -x265-params log-level=none -tag:v hvc1 -pix_fmt yuv420p -c:a aac -f mp4 "$1"
}

generate() {
  local g=$MASTER/generated i t c h
  [[ ! -e $g ]] || die "$g exists; delete it yourself to rebuild it"
  chmod u+w "$MASTER"
  for i in 0 1; do
    t=1200$((i * 20 + 10)); h=0
    for c in F R I; do
      clip "$g/thinkware/cont_rec/REC_2026_01_02_12_00_$((i * 20 + 10))_$c.MP4" $h
      clip "$g/wolfcam-x5/MOVIE/20260105${t}_00000$((i + 1))$c.MP4" $h
      clip "$g/viofo/DCIM/Movie/2026_0104_${t}_00000$((i + 1))$c.MP4" $h
      clip "$g/viofo/DCIM/Movie/Parking/2026_0104_13${t:2}_00001$((i + 1))P$c.MP4" $h
      h=$((h + 90))
    done
    h=0
    for c in Front:F Rear:R Cabin:C; do
      clip "$g/70mai-t800/Normal/${c%:*}/NO20260103-$t-00000$((i + 1))${c#*:}.MP4" $h
      h=$((h + 90))
    done
    clip "$g/miltona/FILE260106-$t-00000$((i + 1))F.MOV" 0
    h=0
    for c in A B C D; do
      clip "$g/generic-4-camera/2026_01_07_${t}_$c.MP4" $h
      h=$((h + 90))
    done
  done
  clip "$g/viofo/DCIM/Movie/RO/2026_0104_120050_000003F.MP4" 0
  # Older Thinkware names have no interior camera.
  rm "$g"/thinkware/cont_rec/*_I.MP4
  mkdir -p "$g/thinkware"/{evt_rec,manual_rec,parking_rec}
  chmod -R a-w "$MASTER"
}

cmd=${1:-help}
(($# == 0)) || shift
case $cmd in
  help | -h | --help) usage ;;
  list | card | archive | app | clean | verify | generate)
    [[ -d $MASTER ]] || die "no test footage at $ROOT"
    ;;
  *) usage 2 >&2 ;;
esac
case $cmd in
  card) make_card "$@" ;;
  archive) make_archive "$@" ;;
  app) run_app "$@" ;;
  *) "$cmd" "$@" ;;
esac
