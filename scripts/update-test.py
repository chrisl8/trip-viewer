#!/usr/bin/env python3
"""Makes libraries with old releases of the app, opens them with this version, and
checks that everything in them is still there.

Linux only, and only where the private test footage is (see test-data.sh).
Nothing appears on the desktop, and deleted test files stay out of its trash.

    python3 scripts/update-test.py                  build this checkout and test it
    python3 scripts/update-test.py --app <binary>   test a finished build instead
    python3 scripts/update-test.py --only 0.3.3     update from one release

The old releases are downloaded from GitHub once, into ~/.cache. Each one scans,
tags, makes timelapses, merges two trips and deletes a clip, as its user would.
"""

import argparse
import hashlib
import os
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path

sys.dont_write_bytecode = True
from real_app import Browser, build, run_in_display, test_data, wait_for_turn  # noqa: E402

NAME = "update-test"
CACHE = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache", "trip-viewer-tests")

# The last release of each way a library was stored, and the last release. When
# you publish one, replace the last line if nothing about libraries changed, and
# add a line if something did.
RELEASES = {
    "0.2.0": "09414eac1225c8432f428c84685ed85a145ff398e636e113b3badd4eb3ab4da2",  # No timelapses or merges. The database is in the app's folder.
    "0.3.3": "36430571a88cab6055b390eac77133c3d43bdd3fc2b272a8a1db89469ad56e2e",  # The same place, with timelapses, merges and settings in it.
    "0.4.2": "40c30334f56f103763de427bf0b628f3865e8e7f5c13f8e39120758e7b412366",  # The first public one with the database in the library.
    "0.9.1": "273b623161cfe192b5a2579634e877c4cfea538aaeed93540ddc28d64e38fa53",  # The last one that lost tags and merges.
    "0.10.2": "31d75b21017846358b267ab24eb89dbb0c7fbd8cc971366293ef564e27bf915e",  # The last one that forgot a trip's clips with its last original.
    "0.10.3": "9e4c51c2105543c287dcc9e81c2c77e6f67f58a0e7ec1f2a80785acd598a4887",
}

RELEASE_PROGRAMS = {}

# Updates to test: the release that makes the library, and one that opens it
# before this version does.
UPDATES = {version: (version, None) for version in RELEASES}
# Versions 0.4.0 to 0.9.1 lost tags and merges in this update. This version has
# to bring them back (see restore_lost.rs).
UPDATES["0.3.3-0.9.1"] = ("0.3.3", "0.9.1")


def old_release(version):
    """The program of an old release. It runs with this computer's libraries."""
    folder = CACHE / version
    program = folder / "squashfs-root/usr/bin/tripviewer"
    if program.exists():
        return program
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    image = folder / "app.AppImage"
    url = "https://github.com/chrisl8/trip-viewer/releases/download"
    print(f"downloading version {version}", flush=True)
    urllib.request.urlretrieve(f"{url}/v{version}/Trip.Viewer_{version}_amd64.AppImage", image)
    with image.open("rb") as f:
        if hashlib.file_digest(f, "sha256").hexdigest() != RELEASES[version]:
            sys.exit(f"{image} isn't the file that was released")
    image.chmod(0o755)
    subprocess.run(
        [image, "--appimage-extract", "usr/bin/tripviewer"],
        cwd=folder,
        env={**os.environ, "APPIMAGELAUNCHER_DISABLE": "1"},
        stdout=subprocess.DEVNULL,
        check=True,
    )
    image.unlink()
    return program


def call(app, command, **args):
    """Calls a command of the app, as its page does."""
    answer = app.run(
        "const done = arguments[2];"
        "window.__TAURI_INTERNALS__.invoke(arguments[0], arguments[1])"
        ".then((ok) => done({ ok }), (error) => done({ error: JSON.stringify(error) }))",
        command,
        args,
        wait=True,
    )
    if "error" in answer:
        sys.exit(f"{command} failed: {answer['error']}")
    return answer["ok"]


def wait_until(what, done, seconds=120):
    for _ in range(seconds * 5):
        if done():
            return
        time.sleep(0.2)
    sys.exit(f"gave up waiting for {what}")


def numbers(version):
    return tuple(int(n) for n in version.split("."))


def make_library(app, version, archive):
    """What a user of the old release would have done. Returns how many trips are left."""
    folder = str(archive / "Videos" if numbers(version) < (0, 4) else archive)

    def scan():
        return call(app, "scan_folder", path=folder)["trips"]

    trips = scan()
    clips = [clip for trip in trips for clip in trip["segments"]]
    call(app, "add_user_tag", segmentIds=[c["id"] for c in clips[1:4]], name="keep", note="mine")
    # So large that every clip is there.
    call(app, "add_place", name="Test place", lat=39.0, lon=-94.5, radiusM=20000000.0)
    scans = [s["id"] for s in call(app, "list_scans")]
    call(app, "start_scan", scanIds=scans, scope="all")
    if numbers(version) >= (0, 3):
        call(app, "test_ffmpeg", path=shutil.which("ffmpeg"))
        # One small camera and speed, to be quick.
        options = {"tripIds": None, "tiers": ["60x"], "channels": ["I"], "scope": "newOnly"}
        call(app, "start_timelapse", args=options)

        def finished():
            jobs = call(app, "list_timelapse_jobs")
            if any(job["status"] == "failed" for job in jobs):
                sys.exit(f"version {version} couldn't make the timelapses: {jobs}")
            return len(jobs) == len(trips) and all(job["status"] == "done" for job in jobs)

        wait_until("the timelapses", finished)
    with closing(sqlite3.connect(f"file:{database(version, archive)}?mode=ro", uri=True)) as db:
        # Each clip once for each scan.
        runs = "SELECT COUNT(*) FROM scan_runs"
        wait_until(
            "the scans", lambda: db.execute(runs).fetchone()[0] == len(clips) * len(scans)
        )
    if numbers(version) >= (0, 3):
        first, second = (trip["id"] for trip in trips)
        call(
            app,
            "merge_trips",
            primaryTripId=first,
            absorbedTripIds=[second],
            strategy="concatWherePossible",
        )
        trips = scan()
        # The trip's id comes from this clip.
        clip = trips[0]["segments"][0]
        call(
            app,
            "delete_segments_to_trash",
            segmentIds=[clip["id"]],
            inMemoryPaths={clip["id"]: [c["filePath"] for c in clip["channels"]]},
            acceptIncomplete=True,
            acceptKept=True,
        )
    return len(trips)


def app_folder(archive):
    return archive.parent.parent / "profiles" / archive.name / "data/com.tripviewer.app"


def database(version, archive):
    if numbers(version) < (0, 4):
        return app_folder(archive) / "tripviewer.db"
    return archive / ".tripviewer/tripviewer.db"


def what_is_in(path):
    """Everything in a library, without the ids and the kind of path, which an update
    may change. Clips and trips go by their times."""
    with closing(sqlite3.connect(f"file:{path}?mode=ro", uri=True)) as db:

        def rows(sql):
            return db.execute(sql).fetchall()

        def columns(table):
            return [row[1] for row in rows(f"PRAGMA table_info({table})")]

        deleted = "is_tombstone" if "is_tombstone" in columns("segments") else "0"
        clips = {
            id: (start, Path(file).name, bool(gone))
            for id, start, file, gone in rows(
                f"SELECT id, start_time_ms, master_path, {deleted} FROM segments"
            )
        }
        trips = {
            trip: tuple(
                clips[id]
                for (id,) in rows(
                    f"SELECT id FROM segments WHERE trip_id = '{trip}' ORDER BY start_time_ms"
                )
            )
            for (trip,) in rows("SELECT id FROM trips")
        }
        found = {
            "the trips and their clips": trips.values(),
            "the tags": [
                (clips.get(clip, clip), trips.get(trip, trip), *rest)
                for clip, trip, *rest in rows(
                    "SELECT segment_id, trip_id, name, category, source, scan_id, note,"
                    " start_ms, end_ms FROM tags"
                )
            ],
            "the places": rows("SELECT name, lat, lon, radius_m FROM places"),
            "which scans are done": [
                (clips.get(clip, clip), *rest)
                for clip, *rest in rows("SELECT segment_id, scan_id, version, status FROM scan_runs")
            ],
            "the timelapses": [],
        }
        if columns("timelapse_jobs"):
            found["the timelapses"] = [
                (trips.get(trip, trip), Path(file or "").name, *rest)
                for trip, file, *rest in rows(
                    "SELECT trip_id, output_path, tier, channel, status, speed_curve_json"
                    " FROM timelapse_jobs"
                )
            ]
        return {name: sorted(map(repr, list)) for name, list in found.items()}


def files_in(archive):
    """The size and time of each file, which change if anything writes to it."""
    return {
        str(path.relative_to(archive)): (path.stat().st_size, path.stat().st_mtime_ns)
        for path in archive.glob("**/*")
        if path.is_file() and ".tripviewer" not in path.parts
    }


def inside(old, between, new, update, archive):
    version, damaging = UPDATES[update]
    archive = Path(archive)
    failed = []

    def check(name, actual, expected):
        good = actual == expected
        print(f"{'ok    ' if good else 'FAILED'} {name}", flush=True)
        if good:
            return
        failed.append(name)
        if isinstance(expected, list):
            lost = [f"missing: {x}" for x in expected if x not in actual]
            extra = [f"should not be there: {x}" for x in actual if x not in expected]
            for line in lost + extra or ["the same things, but not equally often"]:
                print(f"         {line[:400]}")
        else:
            print(f"         expected {expected!r}, got {actual!r}")

    with Browser(old) as app:
        trips = make_library(app, version, archive)
    before, files = what_is_in(database(version, archive)), files_in(archive)
    timelapses = numbers(version) >= (0, 3)
    # Otherwise an empty library would pass.
    check("the old release tagged 3 clips", sum("'mine'" in t for t in before["the tags"]), 3)
    check("timelapses it made", len(before["the timelapses"]), int(timelapses))
    left = sum(t.count(".MP4'") for t in before["the trips and their clips"])
    check("clips that are left", left, 4 if timelapses else 5)

    if damaging:
        with Browser(between) as app:
            app.find("//button[contains(., 'Import from SD')][not(@disabled)]")
            database_now = database(damaging, archive)
            wait_until(
                "the damage",
                lambda: database_now.exists()
                and len(what_is_in(database_now)["the trips and their clips"]) > trips,
            )
        now = what_is_in(database_now)["the tags"]
        check(f"{damaging} loses 2 of the 3 tags", sum("'mine'" in t for t in now), 1)
        # The app's own tags come back when the user scans the clips again.
        before["the tags"] = [t for t in before["the tags"] if "'mine'" in t]
        del before["which scans are done"]

    for start in ("Update", "Start again"):
        print(f"\n{start}", flush=True)
        with Browser(new) as app:
            app.find("//button[contains(., 'Import from SD')][not(@disabled)]")

            def shown():
                return app.run(
                    "return document.querySelectorAll('button[aria-label=\"Trip actions\"]').length"
                )

            for _ in range(150):
                if shown() == trips:
                    break
                time.sleep(0.2)
            time.sleep(1)  # Notice trips that only show up or go a moment later.
            check(f"the list shows {trips} trips", shown(), trips)
            if timelapses:
                check(
                    "ffmpeg is still set up",
                    call(app, "get_timelapse_settings")["ffmpegPath"],
                    shutil.which("ffmpeg"),
                )
        after = what_is_in(database("0.4.0", archive))
        if damaging:
            after["the tags"] = [t for t in after["the tags"] if "'mine'" in t]
        for name, expected in before.items():
            check(f"{name} are the same ({len(expected)})", after[name], expected)
        check("no file was changed, moved or deleted", files_in(archive), files)
        with closing(sqlite3.connect(archive / ".tripviewer/tripviewer.db")) as db:
            check("the database is intact", db.execute("PRAGMA integrity_check").fetchall(), [("ok",)])
    if failed:
        print(f"\n{len(failed)} FAILED")
    return 1 if failed else 0


def update_from(update, app):
    version, damaging = UPDATES[update]
    # Its own files, so releases and other checkouts can test at the same time.
    name = f"{NAME}-{update.replace('.', '-')}-{os.getpid()}"
    # Before 0.4, a library was no setting: the new version has to find it.
    sandbox = [name] + (["--own-settings"] if numbers(version) < (0, 4) else [])
    try:
        archive = test_data("archive", name, "short-merge")
        passed, text = run_in_display(
            __file__,
            [update, archive],
            app,
            sandbox,
            old_apps=[RELEASE_PROGRAMS[v] for v in (version, damaging or version)],
        )
    finally:
        test_data("clean", name)
    print(f"\nfrom {update}:\n{text}", end="", flush=True)
    return passed


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--app", help="a finished build to test, instead of building")
    parser.add_argument("--only", choices=UPDATES, help="do one of the updates")
    parser.add_argument("--inside", nargs=5, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.inside:
        return inside(*args.inside)

    app = build(args.app)
    turn = wait_for_turn(alone=False)  # noqa: F841
    updates = [args.only] if args.only else list(UPDATES)
    with ThreadPoolExecutor(len(RELEASES)) as pool:
        # First, so that two updates don't download the same one.
        RELEASE_PROGRAMS.update(zip(RELEASES, pool.map(old_release, RELEASES)))
        results = list(pool.map(lambda update: update_from(update, app), updates))
    if all(results):
        print("\nALL UPDATE CHECKS PASSED")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
