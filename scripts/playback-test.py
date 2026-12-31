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
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TEST_DATA = REPO / "scripts/test-data.sh"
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
# For each camera while measuring. A jump normally takes up to 22, and that bug
# took 67-78.
MAX_REQUESTS = 40
# On the slow disk, a jump may hurt for a while, but playback has to recover.
RECOVERY_WINDOW_S = 3
MAX_RECOVERY_S = 14

# Milliseconds per request and MB/s for all cameras together, like a USB hard
# drive that is also doing something else.
SLOW_DISK = "15,60"
RUNS = {"full speed": {}, "slow disk": {"TRIPVIEWER_SLOW_DISK": SLOW_DISK}}

# Reads every <video> ten times a second.
MEASURE = """
const [seconds, done] = arguments;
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
let apart = 0;
const timer = setInterval(async () => {
  const now = read(), wall = (performance.now() - t0) / 1000;
  apart = Math.max(apart, ...now.map((t) => Math.abs(t - now[0])));
  if (wall < seconds) return;
  clearInterval(timer);
  const after = await reads();
  done({
    requests: after && after.map((a, i) => a.requests - before[i].requests),
    apart,
    from: first[0],
    speeds: now.map((t, i) => (t - first[i]) / (wall * videos[i].playbackRate)),
  });
}, 100);
})();
"""


class Browser:
    def __init__(self, app):
        options = {"binary": app, "args": []}
        reply = self.send(
            "POST",
            "/session",
            {"capabilities": {"alwaysMatch": {"webkitgtk:browserOptions": options}}},
        )
        self.session = f"/session/{reply['sessionId']}"
        self.send("POST", f"{self.session}/timeouts", {"script": 30000, "implicit": 20000})

    @staticmethod
    def send(method, path, body=None):
        request = urllib.request.Request(
            f"http://127.0.0.1:{PORT}{path}",
            method=method,
            data=None if body is None else json.dumps(body).encode(),
            headers={"Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return json.load(response)["value"]
        except urllib.error.HTTPError as e:
            sys.exit(f"playback-test: {path} failed: {e.read().decode()[:500]}")

    def find(self, xpath):
        found = self.send(
            "POST", f"{self.session}/element", {"using": "xpath", "value": xpath}
        )
        return next(iter(found.values()))

    def click(self, xpath):
        self.send("POST", f"{self.session}/element/{self.find(xpath)}/click", {})

    def button(self, text):
        self.click(f"//button[contains(normalize-space(.), '{text}')]")

    def run(self, script, *args, wait=False):
        kind = "async" if wait else "sync"
        return self.send(
            "POST", f"{self.session}/execute/{kind}", {"script": script, "args": list(args)}
        )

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
    driver = subprocess.Popen(["WebKitWebDriver", f"--port={PORT}"])
    try:
        for _ in range(50):
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{PORT}/status", timeout=1)
                break
            except OSError:
                time.sleep(0.1)
        browser = Browser(app)
        failed = []

        def keeps_up(result):
            return (
                len(result["speeds"]) == 3
                and min(result["speeds"]) >= MIN_SPEED
                and max(result["speeds"]) <= MAX_SPEED
                and result["apart"] <= MAX_APART_S
            )

        def check(name):
            started = time.monotonic()
            if slow:
                time.sleep(0.5)  # Don't measure what was playing before.
                while True:
                    recovery = time.monotonic() - started
                    result = browser.run(MEASURE, RECOVERY_WINDOW_S, wait=True)
                    if result["requests"] is None:
                        sys.exit("playback-test: the slow disk needs a debug build")
                    good = keeps_up(result)
                    if good or recovery > MAX_RECOVERY_S:
                        break
                good = good and recovery <= MAX_RECOVERY_S
                extra = f", recovered after {recovery:.0f} s" if good else ", didn't recover"
            else:
                time.sleep(SETTLE_S)
                result = browser.run(MEASURE, MEASURE_S, wait=True)
                requests = result["requests"]
                good = keeps_up(result) and max(requests or [0]) <= MAX_REQUESTS
                extra = f", requests {requests}" if requests else ""
            if not good:
                failed.append(name)
            print(
                f"{'ok    ' if good else 'FAILED'} {name}: from {result['from']:.1f} s, speed "
                + ", ".join(f"{s:.0%}" for s in result["speeds"])
                + f", at most {result['apart']:.2f} s apart{extra}",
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
    finally:
        # Quitting the driver closes the app.
        driver.terminate()
        driver.wait()


def inside(app):
    """Runs in the virtual display."""
    if os.environ.get("DISPLAY") == ":0":
        sys.exit("playback-test: refusing to run on the real desktop")
    launcher = Path(os.environ["PLAYBACK_TEST_DIR"]) / "launch"
    launcher.write_text(
        f'#!/usr/bin/env bash\nexec bash "{TEST_DATA}" app {ARCHIVE} -- "{app}" "$@"\n'
    )
    launcher.chmod(0o755)
    os.environ.update(TAURI_AUTOMATION="true", TAURI_WEBVIEW_AUTOMATION="true")
    code = 1
    try:
        code = play_through(str(launcher))
    finally:
        (launcher.parent / "exit").write_text(str(code))


def run_app(app, extra_env):
    """Plays the trip in a fresh copy of the app and archive."""
    data = ["bash", str(TEST_DATA)]
    subprocess.run([*data, "clean", ARCHIVE], check=True)
    subprocess.run(
        [*data, "archive", ARCHIVE, "short-merge", "--processed"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    with tempfile.TemporaryDirectory() as tmp:
        # kwin splits a command with arguments itself, so give it a script.
        script = Path(tmp) / "inside"
        log = Path(tmp) / "log"
        script.write_text(
            f'#!/usr/bin/env bash\npython3 "{Path(__file__).resolve()}" --inside --app "{app}"'
            f' > "{tmp}/out" 2> "{log}"\n'
        )
        script.chmod(0o755)
        # Never on the desktop's own D-Bus: kwin quitting there breaks its
        # keyboard shortcuts.
        session = subprocess.Popen(
            ["dbus-run-session", "--", "kwin_wayland", "--virtual", "--xwayland"]
            + ["--width", "1600", "--height", "1000", "--exit-with-session", str(script)],
            env={**os.environ, **extra_env, "PLAYBACK_TEST_DIR": tmp, "GDK_BACKEND": "x11"},
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        try:
            session.wait(timeout=240)
        except subprocess.TimeoutExpired:
            print("playback-test: gave up after 4 minutes")
        finally:
            try:
                os.killpg(session.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        out, code = Path(tmp) / "out", Path(tmp) / "exit"
        text = out.read_text() if out.exists() else ""
        print(text, end="", flush=True)
        passed = code.exists() and code.read_text() == "0"
        if not passed and log.exists():
            lines = [l for l in log.read_text().splitlines() if "[video-server]" not in l]
            print("\n".join(lines[-15:]), file=sys.stderr)
    subprocess.run([*data, "clean", ARCHIVE], check=True)
    return passed, text


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--app", help="a finished build to test, instead of building")
    parser.add_argument("--only", choices=RUNS, help="do one of the runs")
    parser.add_argument("--inside", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.inside:
        return inside(args.app)

    for tool in ("kwin_wayland", "WebKitWebDriver", "dbus-run-session"):
        if not shutil.which(tool):
            sys.exit(f"playback-test: {tool} is missing")
    app = args.app
    if not app:
        subprocess.run(
            ["npx", "tauri", "build", "--debug", "--no-bundle"], cwd=REPO, check=True
        )
        app = REPO / "src-tauri/target/debug/tripviewer"
    app = Path(app).resolve(strict=True)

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
