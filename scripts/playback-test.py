#!/usr/bin/env python3
"""Plays a real trip in the real app and checks that no camera falls behind.

Linux only, and only where the private test footage is (see test-data.sh).
Nothing appears on the desktop: the app runs in a virtual display of its own.

    python3 scripts/playback-test.py                  build this checkout and test it
    python3 scripts/playback-test.py --app <binary>   test a finished build instead

Plays the trip twice: once at full speed, and once with files coming from a
pretend slow hard drive (test_disk.rs), where it only has to recover soon after
each jump. The first run also counts how often the player asks for another part
of a file, because a fast computer hides wasted reads. Only builds made with
`--debug` can count or slow down; others get the first run without counts.

Takes about two and a half minutes after building. Needs kwin_wayland,
WebKitWebDriver (part of WebKitGTK, separate on some distributions) and a
graphics card that can decode the footage. A build started with `tauri dev`
doesn't work, because it has no page of its own.
"""

import argparse
import os
import sys
import time

sys.dont_write_bytecode = True
from real_app import Browser, build, run_in_display, test_data  # noqa: E402

ARCHIVE = "playback-test"
PORT = 4479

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
# For each camera while measuring. A jump normally takes up to 22, and that bug
# took 67-78.
MAX_REQUESTS = 40
# On the slow disk, a jump may hurt for a while, but playback has to recover.
RECOVERY_WINDOW_S = 3
MAX_RECOVERY_S = 14

# Start once other programs use less than this, or after waiting this long.
QUIET_CPU = 0.15
MAX_WAIT_S = 180

# Milliseconds per request and MB/s for all cameras together, like a USB hard
# drive that is also doing something else.
SLOW_DISK = "15,60"
RUNS = {"full speed": {}, "slow disk": {"TRIPVIEWER_SLOW_DISK": SLOW_DISK}}

# Reads every <video> ten times a second.
MEASURE = """
const [seconds, maxApart, done] = arguments;
const videos = [...document.querySelectorAll("video")];
const read = () => videos.map((v) => v.currentTime);
const reads = async () => {
  const reply = await fetch(new URL("/playback-test/reads", videos[0].src));
  if (!reply.ok) return null;
  const files = await reply.json();
  return videos.map((v) => files[new URL(v.src).pathname] ?? { requests: 0 });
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
    apart,
    timeApart,
    from: first[0],
    speeds: now.map((t, i) => (t - first[i]) / (wall * videos[i].playbackRate)),
  });
}, 100);
})();
"""


class CpuUse:
    """How busy the whole computer has been since this was made, from 0 to 1."""

    def __init__(self):
        self.start = self.read()

    @staticmethod
    def read():
        with open("/proc/stat") as f:
            times = [int(n) for n in f.readline().split()[1:9]]
        return sum(times), times[3] + times[4]  # idle and waiting for a drive

    def now(self):
        total, idle = (b - a for a, b in zip(self.start, self.read()))
        return 1 - idle / total if total else 0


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
    def jump(self, trip_s):
        """Click the timeline, as a user would."""
        x, y = self.run(
            "const r = document.querySelector('svg.cursor-pointer.select-none')"
            ".getBoundingClientRect();"
            "return [r.left + r.width * arguments[0], r.top + r.height / 2]",
            trip_s / TRIP_S,
        )
        self.send(
            "POST",
            f"{self.session}/actions",
            {
                "actions": [
                    {
                        "type": "pointer",
                        "id": "mouse",
                        "actions": [
                            {"type": "pointerMove", "duration": 0, "x": round(x), "y": round(y)},
                            {"type": "pointerDown", "button": 0},
                            {"type": "pause", "duration": 100},
                            {"type": "pointerUp", "button": 0},
                        ],
                    }
                ]
            },
        )

    def details(self):
        self.button("Settings")
        self.button("Copy playback details")
        self.find("//textarea[@aria-label='Playback details']")
        return self.run("return document.querySelector('textarea').value")


def play_through(app):
    slow = "TRIPVIEWER_SLOW_DISK" in os.environ
    with Player(app, PORT) as browser:
        failed = []

        def keeps_up(result):
            return (
                len(result["speeds"]) == 3
                and min(result["speeds"]) >= MIN_SPEED
                and max(result["speeds"]) <= MAX_SPEED
                and result["timeApart"] <= (0 if slow else MAX_TIME_APART_S)
            )

        def check(name):
            started = time.monotonic()
            cpu = CpuUse()
            if slow:
                time.sleep(0.5)  # Don't measure what was playing before.
                while True:
                    recovery = time.monotonic() - started
                    result = browser.run(MEASURE, RECOVERY_WINDOW_S, MAX_APART_S, wait=True)
                    if result["requests"] is None:
                        sys.exit("playback-test: the slow disk needs a debug build")
                    good = keeps_up(result)
                    if good or recovery > MAX_RECOVERY_S:
                        break
                good = good and recovery <= MAX_RECOVERY_S
                extra = f", recovered after {recovery:.0f} s" if good else ", didn't recover"
            else:
                time.sleep(SETTLE_S)
                result = browser.run(MEASURE, MEASURE_S, MAX_APART_S, wait=True)
                requests = result["requests"]
                good = keeps_up(result) and max(requests or [0]) <= MAX_REQUESTS
                extra = f", requests {requests}" if requests else ""
                if result["timeApart"]:
                    extra += f", OUT OF SYNC for {result['timeApart']:.1f} s"
            if not good:
                failed.append(name)
            print(
                f"{'ok    ' if good else 'FAILED'} {name}: from {result['from']:.1f} s, speed "
                + ", ".join(f"{s:.0%}" for s in result["speeds"])
                + f", at most {result['apart']:.2f} s apart{extra}, CPU {cpu.now():.0%}",
                flush=True,
            )

        browser.button(TRIP)
        time.sleep(4)
        browser.click("//button[normalize-space(.)='Play']")
        check("play from the start")
        browser.jump(81)
        check("jump to 8 s into another clip")
        browser.jump(90)
        check("jump within the clip")
        browser.jump(55)
        check("jump back to an earlier clip")
        browser.jump(150)
        check("jump far into a clip")
        browser.jump(20)
        time.sleep(1)
        browser.button("8× Daily")
        check("switch to 8x")
        browser.button("16× Quick")
        check("switch to 16x")

        if failed:
            print(f"\n{len(failed)} FAILED\n", flush=True)
            print(browser.details())  # Versions before 0.9.2 don't have it.
        return 1 if failed else 0


def run_app(app, extra_env):
    """Plays the trip in a fresh copy of the app and archive."""
    test_data("clean", ARCHIVE)
    test_data("archive", ARCHIVE, "short-merge", "--processed")
    wait_until_quiet()
    passed, text = run_in_display(__file__, [], app, [ARCHIVE], extra_env)
    print(text, end="", flush=True)
    test_data("clean", ARCHIVE)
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
    all_passed = True
    for name in [args.only] if args.only else RUNS:
        print(f"\n{name}:", flush=True)
        passed, output = run_app(app, RUNS[name])
        all_passed = all_passed and passed
        if name == "full speed" and passed and ", requests [" not in output:
            print("SKIPPED the counts and the slow disk: this isn't a debug build")
            break
    if all_passed:
        print("\nALL PLAYBACK CHECKS PASSED")
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
