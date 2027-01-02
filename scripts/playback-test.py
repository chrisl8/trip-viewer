#!/usr/bin/env python3
"""Plays a real trip in the real app and checks that no camera falls behind.

Linux only, and only where the private test footage is (see test-data.sh).
Nothing appears on the desktop: the app runs in a virtual display of its own.

    python3 scripts/playback-test.py                  build this checkout and test it
    python3 scripts/playback-test.py --app <file>     test a finished build instead: a
                                                      program, an AppImage or a Flatpak

Plays the trip at full speed, also fullscreen, and then with a pretend slow hard
drive (test_disk.rs), little memory, no video decoding on the graphics card, and a
slow CPU.
There it only has to recover soon after each jump. The first run also counts how
often the player asks for another part of a file and how much it gets, because a
fast computer hides wasted reads. Only builds made with `--debug` can count or have the slow drive;
others do without.

Takes about seven minutes after building. --only does one of the runs. Needs
kwin_wayland, WebKitWebDriver (part of WebKitGTK, separate on some distributions) and a
graphics card that can decode the footage. A build started with `tauri dev`
doesn't work, because it has no page of its own.
"""

import argparse
import os
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
from real_app import (  # noqa: E402
    WAYLAND,
    Browser,
    build,
    descendants,
    run_in_display,
    test_data,
    wait_for_turn,
)

ARCHIVE = f"playback-test-{os.getpid()}"  # Other checkouts may be testing too.

# The three clips of short-merge's first trip are 47, 26 and 123 seconds long.
TRIP = "3 segments"
TRIP_S = 196
SETTLE_S = 2
MEASURE_S = 6
# A camera may stop once for data right after a jump, which costs up to 8%. The
# Wolf Box bug this test was written for gave 58-67%.
MIN_SPEED = 0.85
# Faster means the video was still moving to its new place.
MAX_SPEED = 1.15
# The app corrects cameras over 0.5 s apart (REANCHOR_DRIFT_S in SyncEngine.ts),
# and checks once a second. That bug gave 0.9-1.8 s.
MAX_APART_S = 0.7
# After a jump, a camera sometimes stops for data and falls 1-2 s behind until
# the app moves it back, even on an idle computer. That is a known problem of
# the app, so it only fails here, at full speed, if it lasts longer than this.
MAX_TIME_APART_S = 3
# From clicking Play to the first movement. Play is clicked TRIP_SHOWN_S after the
# trip, which must be longer: an old sound library in the AppImage made the first
# video stand still for just as long (see ci-libpulse.sh).
MAX_START_S = 3
TRIP_SHOWN_S = 4
# For each camera while measuring. Normal are 2 requests and 80 MB. When WebKit
# copied whole clips (see loadVideo in videoLifecycle.ts), a jump took up to 22
# requests and 650 MB, and the Wolf Box bug 67-78 requests.
MAX_REQUESTS = 10
MAX_MB = 200
# On the slow disk, a jump may hurt for a while, but playback has to recover.
RECOVERY_WINDOW_S = 3
MAX_RECOVERY_S = 14

# Start once other programs use less than this, or after waiting this long.
QUIET_CPU = 0.15
MAX_WAIT_S = 180
# If other programs used more than this during a step, a failed run says little
# about the app, so it is done again, up to this many times in all.
DISTURBED_CPU = 0.2
MAX_TRIES = 3
DISTURBED = "OTHER PROGRAMS WERE BUSY"

# Only the CPU decodes video with these turned off.
NO_GPU_DECODING = "nvh264dec:NONE,nvh265dec:NONE,vulkanh264dec:NONE,vulkanh265dec:NONE"
# What each run changes for the app: its environment, and its systemd limits.
# In all but the first, playback only has to recover.
RUNS = {
    "full speed": ({}, []),
    # Milliseconds per request and MB/s for all cameras together, like a USB hard
    # drive that is also doing something else.
    "slow disk": ({"TRIPVIEWER_SLOW_DISK": "15,60"}, []),
    # Normally the app uses up to 1 GB, not counting files that Linux keeps in
    # memory. It swaps with this, and with 500 MB it can't play at all.
    "little memory": ({}, ["MemoryMax=800M"]),
    "no GPU decoding": ({"GST_PLUGIN_FEATURE_RANK": NO_GPU_DECODING}, ["CPUQuota=400%"]),
    # Normally the app uses 2-4 cores.
    "slow CPU": ({}, ["CPUQuota=150%"]),
}
# Reads every <video> ten times a second.
MEASURE = """
const [seconds, maxApart, done] = arguments;
const videos = [...document.querySelectorAll("video")];
const read = () => videos.map((v) => v.currentTime);
const reads = async () => {
  const reply = await fetch(new URL("/playback-test/reads", videos[0].src));
  if (!reply.ok) return null;
  const files = await reply.json();
  return videos.map((v) => files[new URL(v.src).pathname] ?? { requests: 0, bytes: 0 });
};
(async () => {
const before = await reads();
const first = read(), t0 = performance.now();
let apart = 0, timeApart = 0, last = 0;
const timer = setInterval(async () => {
  const now = read(), wall = (performance.now() - t0) / 1000;
  const spread = Math.max(...now.map((t) => Math.abs(t - now[0])));
  apart = Math.max(apart, spread);
  if (spread > maxApart) timeApart += wall - last;
  last = wall;
  if (wall < seconds) return;
  clearInterval(timer);
  const after = await reads();
  done({
    requests: after && after.map((a, i) => a.requests - before[i].requests),
    megabytes: after && after.map((a, i) => Math.round((a.bytes - before[i].bytes) / 1e6)),
    apart,
    timeApart,
    from: first[0],
    speeds: now.map((t, i) => (t - first[i]) / (wall * videos[i].playbackRate)),
  });
}, 100);
})();
"""


# Whatever else is on top of a video, such as its label, is in its parent.
CAMERAS_FILLING_SCREEN = """
const seen = [...document.querySelectorAll("video")].map((v) => {
  const r = v.getBoundingClientRect();
  const top = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
  return v.parentElement.contains(top) ? r : null;
}).filter(Boolean);
const fills = innerWidth === screen.width && innerHeight === screen.height
  && Math.round(Math.min(...seen.map((r) => r.left))) === 0
  && Math.round(Math.max(...seen.map((r) => r.right))) === innerWidth
  && Math.round(Math.max(...seen.map((r) => r.bottom))) === innerHeight;
// Null while the window and the videos don't match, such as while it shrinks.
return fills ? seen.length : innerWidth < screen.width ? 0 : null;
"""
PLAY = "//button[normalize-space(.)='Play'][not(@disabled)]"
# Front sets the timing, so it has to be the one that stops.
AT_THE_END = """
const videos = [...document.querySelectorAll("video")];
return {
  stopped: videos.every((v) => v.paused) && videos[0].duration - videos[0].currentTime < 0.5,
  times: videos.map((v) => `${v.currentTime.toFixed(1)} of ${v.duration.toFixed(1)} s`).join(", "),
};
"""
ESCAPE = "\ue00c"


class CpuUse:
    """How busy the computer has been since this was made, from 0 to 1."""

    def __init__(self):
        self.start = self.read()
        self.own_start = self.read_own()

    @staticmethod
    def read():
        with open("/proc/stat") as f:
            times = [int(n) for n in f.readline().split()[1:9]]
        return sum(times), times[3] + times[4]  # idle and waiting for a drive

    def now(self):
        total, idle = (b - a for a, b in zip(self.start, self.read()))
        return 1 - idle / total if total else 0

    @staticmethod
    def read_own():
        """The time used by each program in this test's virtual display."""
        # kwin started a script, which started this.
        script = Path(f"/proc/{os.getppid()}/stat").read_text()
        kwin = int(script.rsplit(")", 1)[1].split()[1])
        used = {}
        for pid in descendants(kwin):
            try:
                fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            except OSError:
                continue  # It has quit.
            used[pid] = int(fields[11]) + int(fields[12])
        return used

    def others(self):
        """Only the programs that don't belong to this test."""
        own = sum(t - self.own_start.get(pid, 0) for pid, t in self.read_own().items())
        total = self.read()[0] - self.start[0]
        return max(0, self.now() - own / total) if total else 0


def wait_until_quiet():
    """Playback suffers when something else, such as a compiler, is running."""
    quiet = 0
    for second in range(MAX_WAIT_S):
        cpu = CpuUse()
        time.sleep(1)
        quiet = quiet + 1 if cpu.now() < QUIET_CPU else 0
        if quiet == 3:
            return
        if second == 5:
            print("waiting until the computer is less busy", flush=True)
    print("still busy, so a failure below may not be the app's fault", flush=True)


class Player(Browser):
    def mouse(self, x, y, clicks=1):
        move = {"type": "pointerMove", "duration": 0, "x": round(x), "y": round(y)}
        click = [
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 50},
            {"type": "pointerUp", "button": 0},
            {"type": "pause", "duration": 50},
        ]
        mouse = {"type": "pointer", "id": "mouse", "actions": [move, *click * clicks]}
        self.send("POST", f"{self.session}/actions", {"actions": [mouse]})

    def jump(self, trip_s):
        """Click the timeline, as a user would."""
        x, y = self.run(
            "const r = document.querySelector('svg.cursor-pointer.select-none')"
            ".getBoundingClientRect();"
            "return [r.left + r.width * arguments[0], r.top + r.height / 2]",
            trip_s / TRIP_S,
        )
        self.mouse(x, y)

    def cameras_filling_screen(self):
        """How many cameras can be seen if they fill the screen, or 0 in a window."""
        return self.run(CAMERAS_FILLING_SCREEN)

    def details(self):
        self.button("Settings")
        self.button("Copy playback details")
        self.find("//textarea[@aria-label='Playback details']")
        return self.run("return document.querySelector('textarea').value")


def play_through(app):
    slow = "PLAYBACK_TEST_SLOW" in os.environ
    with Player(app) as browser:
        failed = []

        def keeps_up(result):
            return (
                len(result["speeds"]) == 3
                and min(result["speeds"]) >= MIN_SPEED
                and max(result["speeds"]) <= MAX_SPEED
                and result["timeApart"] <= (0 if slow else MAX_TIME_APART_S)
            )

        def source():
            return browser.run("return document.querySelector('video').src")

        def check(name, instead_of=None):
            started = time.monotonic()
            cpu = CpuUse()
            if slow:
                time.sleep(0.5)  # Don't measure what was playing before.
                while source() == instead_of and time.monotonic() - started < MAX_RECOVERY_S:
                    time.sleep(0.2)
                while True:
                    recovery = time.monotonic() - started
                    result = browser.run(MEASURE, RECOVERY_WINDOW_S, MAX_APART_S, wait=True)
                    if "TRIPVIEWER_SLOW_DISK" in os.environ and result["requests"] is None:
                        sys.exit("playback-test: the slow disk needs a debug build")
                    good = keeps_up(result) and source() != instead_of
                    if good or recovery > MAX_RECOVERY_S:
                        break
                good = good and recovery <= MAX_RECOVERY_S
                extra = f", recovered after {recovery:.0f} s" if good else ", didn't recover"
            else:
                time.sleep(SETTLE_S)
                result = browser.run(MEASURE, MEASURE_S, MAX_APART_S, wait=True)
                requests = result["requests"]
                good = keeps_up(result) and max(requests or [0]) <= MAX_REQUESTS
                good = good and max(result["megabytes"] or [0]) <= MAX_MB
                good = good and source() != instead_of
                extra = f", requests {requests}, MB {result['megabytes']}" if requests else ""
                if result["timeApart"]:
                    extra += f", OUT OF SYNC for {result['timeApart']:.1f} s"
            others = cpu.others()
            if others > DISTURBED_CPU:
                extra += f", {DISTURBED}"
            if not good:
                failed.append(name)
            print(
                f"{'ok    ' if good else 'FAILED'} {name}: from {result['from']:.1f} s, speed "
                + ", ".join(f"{s:.0%}" for s in result["speeds"])
                + f", at most {result['apart']:.2f} s apart{extra}, CPU {cpu.now():.0%}, other programs {others:.0%}",
                flush=True,
            )

        def check_fullscreen(name, expected):
            for _ in range(30):
                cameras = browser.cameras_filling_screen()
                if cameras == expected:
                    break
                time.sleep(0.1)
            else:
                failed.append(name)
            print(f"{'ok    ' if cameras == expected else 'FAILED'} {name}", flush=True)

        def check_clip_ends():
            """A clip must lead to the next one, and the last one must stop."""
            browser.jump(42)  # Five seconds before the first clip ends.
            time.sleep(2)
            before = source()
            time.sleep(5)
            check("play into the next clip", instead_of=before)
            for name, before_end in (
                ("stop at the end", 5),
                # WebKitGTK used to start over at 0:00 after this.
                ("stop at the end after 1.5 s", 1.5),
                ("stop after a jump to the very end", 0.3),
            ):
                browser.jump(TRIP_S - before_end)
                time.sleep(before_end + 4)
                at = browser.run(AT_THE_END)
                if not at["stopped"]:
                    failed.append(name)
                print(
                    f"{'ok    ' if at['stopped'] else 'FAILED'} {name}: {at['times']}",
                    flush=True,
                )
                browser.jump(10)
                if at["stopped"]:  # Otherwise it still plays.
                    browser.click(PLAY)
                time.sleep(1)

        browser.button(TRIP)
        time.sleep(TRIP_SHOWN_S)
        browser.click(PLAY)
        if not slow:
            clicked = time.monotonic()
            while not browser.run("return document.querySelector('video').currentTime > 0.2"):
                if time.monotonic() - clicked > MAX_START_S:
                    failed.append("start playing")
                    break
                time.sleep(0.1)
            took = time.monotonic() - clicked
            print(f"{'FAILED' if failed else 'ok    '} start playing: after {took:.1f} s", flush=True)
        check("play from the start")
        if not slow:
            browser.button("Fullscreen")
            check_fullscreen("show all cameras fullscreen", 3)
            check("play fullscreen")
            browser.press(ESCAPE)
            check_fullscreen("leave fullscreen with Escape", 0)
            box = "const r = document.querySelector('video').getBoundingClientRect();"
            x, y = browser.run(box + "return [r.x + r.width / 2, r.y + r.height / 2]")
            browser.mouse(x, y, clicks=2)
            check_fullscreen("double-click Front to show only that", 1)
            browser.press(ESCAPE)
            check_fullscreen("leave it with Escape", 0)
        browser.jump(81)
        check("jump to 8 s into another clip")
        browser.jump(90)
        check("jump within the clip")
        browser.jump(55)
        check("jump back to an earlier clip")
        browser.jump(150)
        check("jump far into a clip")
        if not slow:
            check_clip_ends()
        browser.jump(20)
        time.sleep(1)
        before = source()
        browser.button("8× Daily")
        check("switch to 8x", instead_of=before)
        before = source()
        browser.button("16× Quick")
        check("switch to 16x", instead_of=before)

        if failed:
            print(f"\n{len(failed)} FAILED\n", flush=True)
            print(browser.details())  # Versions before 0.9.2 don't have it.
        return 1 if failed else 0


def run_app(app, name):
    """Plays the trip in a fresh copy of the app and archive."""
    extra_env, limits = RUNS[name]
    extra_env = {**extra_env, WAYLAND: "1"}
    if name != "full speed":
        extra_env = {**extra_env, "PLAYBACK_TEST_SLOW": "1"}
    for tries in range(1, MAX_TRIES + 1):
        try:
            test_data("archive", ARCHIVE, "short-merge", "--processed")
            wait_until_quiet()
            passed, text = run_in_display(__file__, [], app, [ARCHIVE], extra_env, limits)
        finally:
            test_data("clean", ARCHIVE)
        print(text, end="", flush=True)
        if passed or DISTURBED not in text:
            break
        if tries < MAX_TRIES:
            print("Other programs were busy during that, so it is done again:", flush=True)
    return passed, text


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--app", help="a finished build to test, instead of building")
    parser.add_argument("--only", choices=RUNS, help="do one of the runs")
    parser.add_argument("--inside", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.inside:
        return play_through(args.inside)

    app = build(args.app)
    turn = wait_for_turn(alone=True)  # noqa: F841
    all_passed = counted = True
    for name in [args.only] if args.only else list(RUNS):
        if name == "slow disk" and not counted:
            continue
        print(f"\n{name}:", flush=True)
        passed, output = run_app(app, name)
        all_passed = all_passed and passed
        if name == "full speed" and passed and ", requests [" not in output:
            print("SKIPPED the counts and the slow disk: this isn't a debug build")
            counted = False
    if all_passed:
        print("\nALL PLAYBACK CHECKS PASSED")
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
