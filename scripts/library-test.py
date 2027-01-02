#!/usr/bin/env python3
"""Imports a card, deletes and merges trips and exports a clip in the real app, and
compares every file on the card and in the library with what should be there.

Linux only, and only where the private test footage is (see test-data.sh).
Nothing appears on the desktop, and deleted test files stay out of its trash.

    python3 scripts/library-test.py                  build this checkout and test it
    python3 scripts/library-test.py --app <file>     test a finished build instead: a
                                                     program, an AppImage or a Flatpak

Takes about a minute after building.
"""

import argparse
import hashlib
import os
import sqlite3
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from urllib.parse import unquote

sys.dont_write_bytecode = True
from real_app import (  # noqa: E402
    OPENED_LINK,
    Browser,
    build,
    run_in_display,
    test_data,
    wait_for_turn,
)

NAME = "library-test"

# short-merge holds two trips. The clips of the second one start at 16:36.
TRIP, OTHER_TRIP = "3 segments", "2 segments"
OTHER_TRIP_CLIPS = "2026_09_06_16[3-9]*"
# Things that aren't footage, which an import must leave on the card.
OTHER_FILES = {"front_norm/notes.txt": b"mine", "settings.cfg": b"camera settings"}
# Clips of the event-day set by start time: an hour earlier, then a drive with
# an event after its second clip and another at its end. The rear camera starts
# the last two a second late.
EVENTS_CARD = ["143939_00", "151133_00", "151433_00", "151733_02", "15193[23]_00", "15223[23]_02"]
NOT_NEAR_AN_EVENT = EVENTS_CARD[:2]
MERGE = "//button[normalize-space(.)='Merge']"
TRASH = f".Trash-{os.getuid()}"


def contents(folder, pattern="**/*"):
    """The SHA-256 of every file in a folder, by its path in there."""

    def digest(path):
        with path.open("rb") as f:
            return hashlib.file_digest(f, "sha256").hexdigest()

    files = sorted(p for p in folder.glob(pattern) if p.is_file())
    with ThreadPoolExecutor(8) as pool:
        return {str(p.relative_to(folder)): h for p, h in zip(files, pool.map(digest, files))}


def trashed(archive):
    """The same for the archive's trash, by the names the files had before."""
    names = {}
    for info in (archive / TRASH / "info").glob("*.trashinfo"):
        path = next(l for l in info.read_text().splitlines() if l.startswith("Path="))
        names[info.name.removesuffix(".trashinfo")] = Path(unquote(path[5:])).name
    files = contents(archive / TRASH / "files")
    return {names.get(name, f"{name} (not listed)"): h for name, h in files.items()}


def probe(path, entries):
    """What ffprobe says about a video, one line for each stream."""
    command = ["ffprobe", "-v", "error", "-show_entries", entries, "-of", "csv=p=0", str(path)]
    done = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
    return done.stdout.split()


def by_name(files):
    return {Path(path).name: digest for path, digest in files.items()}


class Test:
    def __init__(self, launcher, card, archive):
        self.launcher, self.card, self.archive = launcher, Path(card), Path(archive)
        self.failed = 0
        self.started = time.monotonic()

    def start(self, trips):
        """Starts the app, and waits until it shows this many trips."""
        self.app = Browser(self.launcher)
        self.app.find("//button[contains(., 'Import from SD')][not(@disabled)]")
        self.wait_for_trips(trips)

    def check(self, name, actual, expected):
        good = actual == expected
        if not good:
            self.failed += 1
        print(f"{'ok    ' if good else 'FAILED'} {name}", flush=True)
        if good:
            return
        if isinstance(expected, dict):
            for path in sorted(expected.keys() | actual.keys()):
                if path not in actual:
                    print(f"         missing: {path}")
                elif path not in expected:
                    print(f"         should not be there: {path}")
                elif actual[path] != expected[path]:
                    print(f"         changed: {path}")
        else:
            print(f"         expected {expected!r}, got {actual!r}")

    def step(self, name):
        print(f"\n{name} (at {time.monotonic() - self.started:.0f} s)", flush=True)

    def trips(self):
        return self.app.run(
            "return document.querySelectorAll('button[aria-label=\"Trip actions\"]').length"
        )

    def wait_for_trips(self, count):
        for _ in range(100):
            if self.trips() == count:
                break
            time.sleep(0.1)
        time.sleep(1)  # Notice trips that only show up or go a moment later.
        self.check(f"the list shows {count} trips", self.trips(), count)

    def open_import(self, delete_from_card, events_only=False):
        self.app.button("Import from SD")
        events = "//label[contains(., 'Only import events')]//input"
        self.check("importing only events is off at first", self.app.is_ticked(events), False)
        if events_only:
            self.app.click(events)
        box = "//label[contains(., 'Delete from card')]//input[not(@disabled)]"
        ticked = self.app.is_ticked(box)
        if ticked != delete_from_card:
            self.app.click(box)
        if self.app.is_ticked(box) != delete_from_card:
            sys.exit("couldn't change 'Delete from card'")
        return ticked

    def finish_import(self):
        """Closes the summary and returns its text."""
        self.app.find("//button[normalize-space(.)='Close']")
        text = self.app.run("return document.querySelector('.fixed.inset-0').innerText")
        self.app.button("Close")
        return text

    def open_merge(self):
        for number in (1, 2):
            self.app.click(f"(//input[starts-with(@aria-label, 'Select trip')])[{number}]")
        self.app.button("Merge…")
        self.app.find("//*[contains(text(), 'becomes the primary')]")

    def open_menu(self, trip, item):
        row = f"//*[contains(text(), '{trip}')]/ancestor::*[.//button[@aria-label='Trip actions']][1]"
        self.app.hover(row)  # The button only shows then.
        self.app.click(f"{row}//button[@aria-label='Trip actions']")
        self.app.button(item)

    def open_delete(self, trip, item):
        self.open_menu(trip, item)
        self.app.find("//div[@role='dialog']//dt[.='Goes']")

    def delete_is_blocked(self):
        return self.app.run(
            "return [...document.querySelectorAll('[role=dialog] button')].at(-1).disabled"
        )

    def confirm_delete(self):
        self.app.click("//div[@role='dialog']//button[starts-with(normalize-space(.), 'Delete ')]")
        for _ in range(200):
            if not self.app.run("return !!document.querySelector('[role=dialog]')"):
                return
            time.sleep(0.1)
        text = self.app.run("return document.querySelector('[role=dialog]').innerText")
        sys.exit(f"the delete dialog didn't close: {text}")


def import_and_delete(t):
    footage = {
        k: v for k, v in contents(t.card).items() if Path(k).suffix in (".MP4", ".JPG")
    }
    full_card = contents(t.card)
    other_files = {k: v for k, v in full_card.items() if k not in footage}
    videos = {k: v for k, v in by_name(footage).items() if k.endswith(".MP4")}
    photos = {k: v for k, v in by_name(footage).items() if k.endswith(".JPG")}
    videos_dir, photos_dir = t.archive / "Videos", t.archive / "Photos"

    def check_library(expected=videos):
        t.check("the library has every clip once, unchanged", contents(videos_dir), expected)
        t.check("the library has every photo once, unchanged", contents(photos_dir), photos)

    def check_card():
        t.check("the card is unchanged", contents(t.card), full_card)
        if contents(t.card).keys() != full_card.keys():
            sys.exit("stopped: the other steps need the clips that are gone from the card")

    t.start(trips=0)

    t.step("Cancel an import that would delete from the card")
    t.check("deleting from the card is the default", t.open_import(True), True)
    t.app.button("Start Import")
    t.app.button("Cancel Import")
    t.finish_import()
    check_card()

    t.step("Import, but keep the clips on the card")
    t.open_import(False)
    t.app.button("Start Import")
    t.check("the summary says so", "kept as you chose" in t.finish_import(), True)
    t.wait_for_trips(2)
    check_library()
    check_card()

    t.step("Import again and delete from the card, but one clip can't be read")
    unreadable = t.card / next(k for k in footage if k.endswith("_R.MP4"))
    unreadable.chmod(0)
    t.check("the last choice was remembered", t.open_import(True), False)
    t.app.button("Start Import")
    summary = t.finish_import()
    unreadable.chmod(0o644)
    t.check("the summary names the clip", unreadable.name in summary, True)
    check_card()
    check_library()

    t.step("Import again and delete from the card")
    t.open_import(True)
    t.app.button("Start Import")
    t.check("the summary has no problems", "Import Complete" in t.finish_import(), True)
    t.check("only the clips and photos are gone from the card", contents(t.card), other_files)
    check_library()
    t.wait_for_trips(2)

    t.step("Delete a trip")
    t.open_delete(TRIP, "Delete trip…")
    t.check("it needs a tick, because there are no timelapses", t.delete_is_blocked(), True)
    t.app.click("//div[@role='dialog']//button[.='Cancel']")
    t.check("Cancel deletes nothing", contents(videos_dir), videos)
    t.open_delete(TRIP, "Delete trip…")
    t.app.click("//div[@role='dialog']//input[@type='checkbox']")
    t.confirm_delete()
    t.wait_for_trips(1)
    kept = by_name(contents(videos_dir, OTHER_TRIP_CLIPS))
    check_library({k: v for k, v in videos.items() if k in kept})
    t.check("that is 6 clips", len(kept), 6)
    deleted = {k: v for k, v in videos.items() if k not in kept}
    t.check("the others are in the trash", trashed(t.archive), deleted)

    t.step("Start the app again")
    t.app.close()
    t.start(trips=1)
    t.app.find(f"//*[contains(text(), '{OTHER_TRIP}')]")
    check_library(kept)


def delete_originals(t):
    videos_dir, timelapses_dir = t.archive / "Videos", t.archive / "Timelapses"
    # `archive` keeps no subfolders here, so these are plain names.
    videos, timelapses = contents(videos_dir), contents(timelapses_dir)
    kept = contents(videos_dir, OTHER_TRIP_CLIPS)

    t.start(trips=2)
    t.step("Delete the originals of a trip with finished timelapses")
    t.open_delete(TRIP, "Delete originals…")
    t.check("it needs no tick", t.delete_is_blocked(), False)
    t.confirm_delete()
    t.wait_for_trips(2)
    t.check("the other trip's clips are left", contents(videos_dir), kept)
    deleted = {k: v for k, v in videos.items() if k not in kept}
    t.check("the originals are in the trash", trashed(t.archive), deleted)
    t.check("every timelapse is left", contents(timelapses_dir), timelapses)

    t.step("Start the app again")
    t.app.close()
    t.start(trips=2)
    t.check("the other trip's clips are left", contents(videos_dir), kept)

    t.step("Try to merge it, which would lose the only copy of its timelapses")
    t.open_merge()
    t.app.find("//*[contains(text(), 'would permanently destroy')]")
    t.app.find(f"{MERGE}[@disabled]")
    t.check("every timelapse is left", contents(timelapses_dir), timelapses)


def import_events(t):
    full_card = contents(t.card)
    clips = {k: v for k, v in full_card.items() if k.endswith(".MP4")}
    far = {k for k in clips if any(Path(k).match(f"*_{c}_*") for c in NOT_NEAR_AN_EVENT)}
    chosen = {k: v for k, v in clips.items() if k not in far}
    videos_dir = t.archive / "Videos"

    t.start(trips=0)
    t.step("Import only events and delete from the card")
    t.open_import(True, events_only=True)
    t.app.button("Start Import")
    summary = t.finish_import()
    t.check("the title says so", "Events Imported" in summary, True)
    t.check("it counts what is left", "6 clips and 6 photos are still on the card" in summary, True)
    t.check("events and the clips around them are there, from every camera",
            contents(videos_dir), by_name(chosen))
    t.check("only those are gone from the card", contents(t.card),
            {k: v for k, v in full_card.items() if k not in chosen})
    t.wait_for_trips(1)

    t.step("Try again without events on the card")
    t.open_import(True, events_only=True)
    t.app.button("Start Import")
    t.check("the summary says so", "No events found, so nothing was imported" in t.finish_import(), True)
    t.check("nothing else is gone from the card", contents(t.card),
            {k: v for k, v in full_card.items() if k not in chosen})

    t.step("Tag the trip, then import the rest, which starts earlier")
    t.app.close()
    with closing(sqlite3.connect(t.archive / ".tripviewer/tripviewer.db")) as db, db:
        db.execute("INSERT INTO tags (trip_id, name, category, source, created_ms)"
                   " SELECT id, 'library-test', 'user', 'user', 0 FROM trips")
    t.start(trips=1)
    t.open_import(True)
    t.app.button("Start Import")
    t.check("the summary has no problems", "Import Complete" in t.finish_import(), True)
    t.wait_for_trips(2)
    t.check("the library has every clip once, unchanged", contents(videos_dir), by_name(clips))
    with closing(sqlite3.connect(t.archive / ".tripviewer/tripviewer.db")) as db:
        tagged = db.execute("SELECT COUNT(*) FROM segments JOIN tags USING (trip_id)"
                            " WHERE name = 'library-test'").fetchall()
    t.check("the tag is on the whole trip", tagged, [(5,)])


def timelapse_lengths(folder):
    """How many seconds the timelapses last, added up by speed and camera."""
    lengths = {}
    for path in folder.glob("*.mp4"):
        kind = path.stem.split("_", 1)[1]
        lengths[kind] = lengths.get(kind, 0) + float(probe(path, "format=duration")[0])
    return lengths


def merge_trips(t):
    videos_dir, timelapses_dir = t.archive / "Videos", t.archive / "Timelapses"
    videos, lengths = contents(videos_dir), timelapse_lengths(timelapses_dir)

    def check_merged():
        t.app.find("//*[contains(text(), '5 segments')]")
        t.check("every clip is still there, unchanged", contents(videos_dir), videos)
        files = sorted(str(p.relative_to(t.archive)) for p in timelapses_dir.glob("*.mp4"))
        t.check("there is one timelapse for each speed and camera", len(files), 9)
        merged = timelapse_lengths(timelapses_dir)
        wrong = {k: (merged.get(k), n) for k, n in lengths.items() if abs(merged.get(k, 0) - n) > 0.2}
        t.check("each lasts as long as the two it was made of", wrong, {})
        database = f"file:{t.archive}/.tripviewer/tripviewer.db?mode=ro"
        with closing(sqlite3.connect(database, uri=True)) as db:
            rows = db.execute("SELECT output_path FROM timelapse_jobs WHERE status = 'done'")
            known = sorted(path for (path,) in rows)
        t.check("the database lists exactly these", known, files)

    t.start(trips=2)
    t.step("Merge two trips with finished timelapses")
    t.open_merge()
    t.app.click(f"{MERGE}[not(@disabled)]")
    t.app.find("//h2[.='Merge complete']")
    summary = t.app.run(
        "return [...document.querySelectorAll('h2')]"
        ".find((h) => h.textContent === 'Merge complete').parentElement.innerText"
    )
    shown = " ".join(summary.split())
    t.check("the summary says what was merged", "Trips merged 2 Renders combined 9" in shown, True)
    t.app.button("Close")
    t.wait_for_trips(1)
    check_merged()

    t.step("Start the app again")
    t.app.close()
    t.start(trips=1)
    check_merged()


def looks_like(picture, clip, second, size, corner, turn=""):
    """How much a part of `picture` looks like that moment of a clip, where 1 is
    the same. The right moment gives 0.92 or more. A tenth of a second off gives
    less than 0.9 for Front and Rear, but not always for Interior, where little
    moves."""
    (width, height), (left, top) = size, corner
    filters = f"[0]crop={width}:{height}:{left}:{top}[a];"
    filters += f"[1]{turn}scale={width}:{height}[b];[a][b]ssim"
    command = ["ffmpeg", "-nostdin", "-i", str(picture), "-ss", str(second), "-i", str(clip)]
    done = subprocess.run(
        [*command, "-lavfi", filters, "-frames:v", "1", "-f", "null", "-"],
        check=True,
        capture_output=True,
        text=True,
    )
    return float(done.stderr.rsplit("All:", 1)[1].split()[0])


def export_clip(t):
    videos_dir, output = t.archive / "Videos", t.archive / "export.mp4"
    videos = contents(videos_dir)
    t.start(trips=2)

    if OPENED_LINK in os.environ:
        t.step("Open a web page, which starts a program of the computer")
        page, opened = "https://example.com/?a=1&b=2", Path(os.environ[OPENED_LINK])
        t.app.run("window.__TAURI_INTERNALS__.invoke('open_link', { url: arguments[0] })", page)
        for _ in range(30):
            if opened.exists() and opened.read_text():
                break
            time.sleep(0.1)
        t.check("the browser gets its address", opened.exists() and opened.read_text(), f"{page}\n")

    def start_export(start, seconds):
        t.open_menu(TRIP, "Export clip…")
        t.app.fill("//label[contains(., 'Start (m:ss)')]/input", start)
        t.app.fill("//label[contains(., 'Length')]/input", seconds)
        t.app.button("Choose file and export")
        t.app.save_as(output, "Export clip")

    t.step("Cancel an export")
    start_export("0:00", "120")
    t.app.button("Cancel export")
    t.app.find("//*[text()='Export cancelled.']")
    t.app.click("//button[normalize-space(.)='Close']")
    left = sorted(p.name for p in t.archive.iterdir() if p.is_file())
    t.check("it leaves no file behind", left, [])

    t.step("Export 5 seconds of all cameras, from the second clip")
    # The first clip lasts 47 seconds, so this starts 3 seconds into the second.
    start_export("0:50", "5")
    t.app.find("//*[text()='Clip exported.']")
    t.app.button("Done")
    t.check("it has H.264 video, and sound", probe(output, "stream=codec_name"), ["h264", "aac"])
    t.check("it lasts 5 seconds", round(float(probe(output, "format=duration")[0]), 1), 5.0)
    picture = t.archive / "frame.png"
    command = ["ffmpeg", "-nostdin", "-v", "error", "-ss", "2", "-i", str(output)]
    subprocess.run([*command, "-frames:v", "1", str(picture)], check=True)
    for camera, clip, size, corner in (
        ("Front", "2026_09_06_162505_02_F.MP4", (1920, 1080), (0, 0)),
        ("Interior", "2026_09_06_162505_02_I.MP4", (640, 360), (1920, 0)),
        ("Rear", "2026_09_06_162506_02_R.MP4", (640, 360), (1920, 360)),
    ):
        score = looks_like(picture, videos_dir / clip, 5, size, corner)
        t.check(f"{camera} shows the right moment ({score:.2f})", score > 0.9, True)
    t.check("the originals are unchanged", contents(videos_dir), videos)


def export_surround(t):
    t.start(trips=0)
    t.app.button("Import from SD")
    t.app.button("Start Import")
    t.finish_import()
    t.wait_for_trips(1)
    videos_dir, output = t.archive / "Videos", t.archive / "export.mp4"
    videos = contents(videos_dir)

    t.step("Export 5 seconds of GM's surround view, which is the first choice")
    t.open_menu("1 segment", "Export clip…")
    surround = "//label[contains(., 'Surround view')]/input"
    t.check("it is chosen", t.app.is_ticked(surround), True)
    t.app.fill("//label[contains(., 'Start (m:ss)')]/input", "1:00")
    t.app.fill("//label[contains(., 'Length')]/input", "5")
    t.app.button("Choose file and export")
    t.app.save_as(output, "Export clip")
    t.app.find("//*[text()='Clip exported.']")
    warnings = "return document.querySelectorAll('.fixed.inset-0 .text-amber-300').length"
    t.check("it has no warnings", t.app.run(warnings), 0)
    t.app.button("Done")
    t.check("it has H.264 video, and no sound", probe(output, "stream=codec_name"), ["h264"])
    t.check("it lasts 5 seconds", round(float(probe(output, "format=duration")[0]), 1), 5.0)
    picture = t.archive / "frame.png"
    command = ["ffmpeg", "-nostdin", "-v", "error", "-ss", "2", "-i", str(output)]
    subprocess.run([*command, "-frames:v", "1", str(picture)], check=True)
    for camera, size, corner, turn in (
        ("ML", (610, 1084), (0, 0), "transpose=cclock,"),
        ("FR", (960, 540), (614, 0), ""),
        ("RR", (960, 540), (614, 544), ""),
        ("MR", (610, 1084), (1578, 0), "transpose=clock,"),
    ):
        clip = next(videos_dir.glob(f"*_{camera}_*"))
        score = looks_like(picture, clip, 62, size, corner, turn)
        t.check(f"{camera} is in its place at the right moment ({score:.2f})", score > 0.9, True)
    t.check("the originals are unchanged", contents(videos_dir), videos)


PARTS = {
    "import": import_and_delete,
    "originals": delete_originals,
    "events": import_events,
    "merge": merge_trips,
    "export": export_clip,
    "surround": export_surround,
}


def inside(launcher, part, card, archive):
    t = Test(launcher, card, archive)
    t.app = None
    try:
        PARTS[part](t)
    finally:
        if t.app:
            t.app.close()
    if t.failed:
        print(f"\n{t.failed} FAILED")
    return 1 if t.failed else 0


def run_part(part, app):
    # Its own files, so parts and other checkouts can test at the same time.
    name = f"{NAME}-{part}-{os.getpid()}"
    try:
        return run_part_in(name, part, app)
    finally:
        test_data("clean", name)


def run_part_in(name, part, app):
    if part in ("originals", "merge", "export"):
        card, sandbox = "", [name]
        archive = test_data("archive", name, "short-merge", "--processed")
    elif part == "surround":
        card = test_data("card", name, "gm-surround-vision")
        archive, sandbox = test_data("archive", name), [name, "--card", name]
    else:
        footage = "short-merge" if part == "import" else "event-day"
        card = test_data("card", name, footage, "photos")
        archive = test_data("archive", name)
        for path, content in OTHER_FILES.items():
            Path(card, path).write_bytes(content)
        if part == "events":
            for clip in Path(card).glob("*/*.MP4"):
                if not any(clip.match(f"*_{c}_*") for c in EVENTS_CARD):
                    clip.unlink()
        sandbox = [name, "--card", name]
    passed, text = run_in_display(__file__, [part, card, archive], app, sandbox)
    print(f"\n{part}:\n{text}", end="", flush=True)
    return passed


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--app", help="a finished build to test, instead of building")
    parser.add_argument("--only", choices=PARTS, help="do one of the parts")
    parser.add_argument("--inside", nargs=4, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.inside:
        return inside(*args.inside)

    app = build(args.app)
    turn = wait_for_turn(alone=False)  # noqa: F841
    parts = [args.only] if args.only else list(PARTS)
    with ThreadPoolExecutor(3) as pool:
        results = list(pool.map(lambda part: run_part(part, app), parts))
    if all(results):
        print("\nALL LIBRARY CHECKS PASSED")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
