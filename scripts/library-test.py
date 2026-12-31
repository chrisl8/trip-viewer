#!/usr/bin/env python3
"""Imports a card and deletes trips in the real app, and compares every file on
the card and in the library with what should be there.

Linux only, and only where the private test footage is (see test-data.sh).
Nothing appears on the desktop, and deleted test files stay out of its trash.

    python3 scripts/library-test.py                  build this checkout and test it
    python3 scripts/library-test.py --app <binary>   test a finished build instead

Takes about a minute after building.
"""

import argparse
import hashlib
import os
import sqlite3
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path

sys.dont_write_bytecode = True
from real_app import Browser, build, run_in_display, test_data  # noqa: E402

NAME = "library-test"
PORT = 4480  # and up, one for each part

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
TRASH = f".Trash-{os.getuid()}/files"


def contents(folder, pattern="**/*"):
    """The SHA-256 of every file in a folder, by its path in there."""

    def digest(path):
        with path.open("rb") as f:
            return hashlib.file_digest(f, "sha256").hexdigest()

    files = sorted(p for p in folder.glob(pattern) if p.is_file())
    with ThreadPoolExecutor(8) as pool:
        return {str(p.relative_to(folder)): h for p, h in zip(files, pool.map(digest, files))}


def by_name(files):
    return {Path(path).name: digest for path, digest in files.items()}


class Test:
    def __init__(self, launcher, card, archive, port):
        self.launcher, self.card, self.archive = launcher, Path(card), Path(archive)
        self.port = port
        self.failed = 0
        self.started = time.monotonic()

    def start(self, trips):
        """Starts the app, and waits until it shows this many trips."""
        self.app = Browser(self.launcher, self.port)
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

    def open_delete(self, trip, item):
        row = f"//*[contains(text(), '{trip}')]/ancestor::*[.//button[@aria-label='Trip actions']][1]"
        self.app.hover(row)  # The button only shows then.
        self.app.click(f"{row}//button[@aria-label='Trip actions']")
        self.app.button(item)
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
    trashed = {k: v for k, v in videos.items() if k not in kept}
    t.check("the others are in the trash", contents(t.archive / TRASH), trashed)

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
    trashed = {k: v for k, v in videos.items() if k not in kept}
    t.check("the originals are in the trash", contents(t.archive / TRASH), trashed)
    t.check("every timelapse is left", contents(timelapses_dir), timelapses)

    t.step("Start the app again")
    t.app.close()
    t.start(trips=2)
    t.check("the other trip's clips are left", contents(videos_dir), kept)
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


PARTS = {"import": import_and_delete, "originals": delete_originals, "events": import_events}


def inside(launcher, part, card, archive):
    t = Test(launcher, card, archive, PORT + list(PARTS).index(part))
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
    print(f"\n{part}:", flush=True)
    # Its own files and port, so the parts can run at the same time.
    name = f"{NAME}-{part}"
    test_data("clean", name)
    if part == "originals":
        card, sandbox = "", [name]
        archive = test_data("archive", name, "short-merge", "--processed")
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
    print(text, end="", flush=True)
    test_data("clean", name)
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
    results = [run_part(part, app) for part in ([args.only] if args.only else PARTS)]
    if all(results):
        print("\nALL LIBRARY CHECKS PASSED")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
