"""Drives a real build of the app for the tests in this folder.

Linux only. The app runs in a virtual display of its own, so nothing appears on
the desktop, and in the sandbox of test-data.sh, so it can't reach real data.
"""

import fcntl
import json
import os
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TEST_DATA = REPO / "scripts/test-data.sh"


# A page may take 30 s to run a script, and 20 s to find something.
ANSWER_S = 60


def descendants(root):
    """The ids of a program and of everything it started."""
    children = {}
    for path in Path("/proc").glob("[0-9]*/stat"):
        try:
            parent = path.read_text().rsplit(")", 1)[1].split()[1]
        except OSError:
            continue  # It has quit.
        children.setdefault(int(parent), []).append(int(path.parent.name))
    found = [root]
    for pid in found:
        found += children.get(pid, [])
    return found


class Browser:
    """The app, started by WebKitWebDriver. Use it with `with`."""

    def __init__(self, app):
        self.looked_for = None
        with socket.socket() as s:  # Another checkout may be testing too.
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        self.url = f"http://127.0.0.1:{port}"
        self.driver = subprocess.Popen(["WebKitWebDriver", f"--port={port}"])
        try:
            self.open(app)
        except BaseException:
            self.close()
            raise

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        # Quitting the driver doesn't always close the app, and the next one must
        # not open the same archive while this one still runs.
        programs = descendants(self.driver.pid)[1:]
        self.driver.terminate()
        self.driver.wait()
        for sig in (signal.SIGTERM, signal.SIGKILL):
            for pid in programs:
                try:
                    os.kill(pid, sig)
                except ProcessLookupError:
                    pass
            for _ in range(50):
                programs = [pid for pid in programs if Path(f"/proc/{pid}").exists()]
                if not programs:
                    return
                time.sleep(0.1)
        sys.exit(f"the app didn't close: {programs}")

    def open(self, app):
        for _ in range(50):
            try:
                urllib.request.urlopen(f"{self.url}/status", timeout=1)
                break
            except OSError:
                time.sleep(0.1)
        options = {"binary": app, "args": []}
        reply = self.send(
            "POST",
            "/session",
            {"capabilities": {"alwaysMatch": {"webkitgtk:browserOptions": options}}},
        )
        self.session = f"/session/{reply['sessionId']}"
        self.send("POST", f"{self.session}/timeouts", {"script": 30000, "implicit": 20000})

    def send(self, method, path, body=None):
        request = urllib.request.Request(
            f"{self.url}{path}",
            method=method,
            data=None if body is None else json.dumps(body).encode(),
            headers={"Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=ANSWER_S) as response:
                return json.load(response)["value"]
        except TimeoutError:
            self.report_freeze(path)
        except urllib.error.HTTPError as e:
            sys.exit(f"{path} failed: {e.read().decode()[:500]}\nlast looked for: {self.looked_for}")

    def report_freeze(self, path):
        """Ends the test, and has the system log where the page hangs."""
        text = f"THE APP FROZE: no answer to {path} in {ANSWER_S} s"
        for pid in descendants(self.driver.pid):
            try:
                name = Path(f"/proc/{pid}/comm").read_text()
            except OSError:
                continue
            if name.startswith("WebKitWebProc"):
                os.kill(pid, signal.SIGABRT)
                time.sleep(10)  # Logging that takes a while.
                text += f"\nSee where it hangs with: coredumpctl info {pid}"
        print(text, flush=True)
        sys.exit(1)

    def find(self, xpath):
        self.looked_for = xpath
        found = self.send(
            "POST", f"{self.session}/element", {"using": "xpath", "value": xpath}
        )
        return next(iter(found.values()))

    def click(self, xpath):
        self.send("POST", f"{self.session}/element/{self.find(xpath)}/click", {})

    def hover(self, xpath):
        element = {"element-6066-11e4-a52e-4f735466cecf": self.find(xpath)}
        move = {"type": "pointerMove", "duration": 0, "origin": element, "x": 0, "y": 0}
        mouse = {"type": "pointer", "id": "mouse", "actions": [move]}
        self.send("POST", f"{self.session}/actions", {"actions": [mouse]})
        time.sleep(0.5)  # Fading in.

    def is_ticked(self, xpath):
        return self.send("GET", f"{self.session}/element/{self.find(xpath)}/selected")

    def fill(self, xpath, text):
        path = f"{self.session}/element/{self.find(xpath)}"
        self.send("POST", f"{path}/clear", {})
        self.send("POST", f"{path}/value", {"text": text})

    def press(self, key):
        """One character. WebDriver's own codes for special keys work too."""
        taps = [{"type": "keyDown", "value": key}, {"type": "keyUp", "value": key}]
        keyboard = {"type": "key", "id": "keyboard", "actions": taps}
        self.send("POST", f"{self.session}/actions", {"actions": [keyboard]})

    def save_as(self, path, title):
        """Types a path into the system's own window for saving a file."""
        for _ in range(50):
            window = ["xdotool", "search", "--onlyvisible", "--name", f"^{title}$"]
            if subprocess.run(window, stdout=subprocess.DEVNULL).returncode == 0:
                break
            time.sleep(0.1)
        else:
            sys.exit(f"the window '{title}' didn't open")
        time.sleep(1)  # It selects its suggested name a moment later.
        for command in (["key", "ctrl+a"], ["type", "--delay", "20", str(path)], ["key", "Return"]):
            subprocess.run(["xdotool", *command], check=True)

    def button(self, text):
        """Waits until the button can be used, as a person would."""
        self.click(f"//button[contains(normalize-space(.), '{text}')][not(@disabled)]")

    def run(self, script, *args, wait=False):
        kind = "async" if wait else "sync"
        return self.send(
            "POST", f"{self.session}/execute/{kind}", {"script": script, "args": list(args)}
        )


def test_data(*args):
    """Runs test-data.sh and returns what it prints."""
    done = subprocess.run(
        ["bash", str(TEST_DATA), *args], check=True, stdout=subprocess.PIPE, text=True
    )
    return done.stdout.strip()


# So that `finally` also cleans up after `kill` and `timeout`.
signal.signal(signal.SIGTERM, lambda *_: sys.exit("stopped"))


def wait_for_turn(alone):
    """Playback has to be tested alone, or tests disturb each other. Keep what this
    returns until the test is over."""
    lock = open(Path(tempfile.gettempdir(), f"tripviewer-tests-{os.getuid()}.lock"), "w")
    kind = fcntl.LOCK_EX if alone else fcntl.LOCK_SH
    try:
        fcntl.flock(lock, kind | fcntl.LOCK_NB)
    except BlockingIOError:
        print("waiting for another test of the real app to finish", flush=True)
        fcntl.flock(lock, kind)
    return lock


def build(app=None):
    """The app to test: the one given, or a new build of this checkout."""
    for tool in ("kwin_wayland", "WebKitWebDriver", "dbus-run-session", "xdotool", "ffprobe"):
        if not shutil.which(tool):
            sys.exit(f"{tool} is missing")
    if not app:
        command = ["npx", "tauri", "build", "--debug", "--no-bundle"]
        subprocess.run(command, cwd=REPO, check=True)
        app = REPO / "src-tauri/target/debug/tripviewer"
    return Path(app).resolve(strict=True)


def run_in_display(
    script, args, app, sandbox_args, extra_env=None, limits=(), timeout=240, old_apps=()
):
    """Runs `script --inside <launcher> <args>` in a virtual display, where the
    launcher starts the app with these arguments of `test-data.sh app`. `limits`
    are systemd settings such as CPUQuota=200%, for the app only. Launchers for
    `old_apps` come before the app's. Returns whether it passed, and what it
    printed."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        launcher, inside, log, out = (tmp / n for n in ("launch", "inside", "log", "out"))
        sandbox = ["bash", str(TEST_DATA), "app", *sandbox_args, "--"]
        launch = shlex.join([*sandbox, str(app)])
        if limits:
            # systemd is only on the desktop's D-Bus, which the app must not use.
            launch = (
                'DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus" '
                + shlex.join(["systemd-run", "--user", "--scope", "--quiet", "--collect"])
                + "".join(f" -p {shlex.quote(limit)}" for limit in limits)
                + ' env DBUS_SESSION_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" '
                + launch
            )
        launcher.write_text(f'#!/usr/bin/env bash\n{launch} "$@"\n')
        launchers = []
        for old_app in old_apps:
            old = tmp / f"launch-old-{len(launchers)}"
            old.write_text(f'#!/usr/bin/env bash\n{shlex.join([*sandbox, str(old_app)])} "$@"\n')
            old.chmod(0o755)
            launchers.append(str(old))
        launchers.append(str(launcher))
        # kwin splits a command with arguments itself, so give it a script.
        command = shlex.join(
            ["python3", str(Path(script).resolve()), "--inside", *launchers, *args]
        )
        inside.write_text(
            "#!/usr/bin/env bash\n"
            'if [[ $DISPLAY == :0 ]]; then echo "refusing to run on the real desktop"; exit 1; fi\n'
            f'{command} > "{out}" 2> "{log}"\necho $? > "{tmp}/exit"\n'
        )
        launcher.chmod(0o755)
        inside.chmod(0o755)
        # Never on the desktop's own D-Bus: kwin quitting there breaks its
        # keyboard shortcuts.
        session = subprocess.Popen(
            ["dbus-run-session", "--", "kwin_wayland", "--virtual", "--xwayland"]
            + ["--socket", f"wayland-{tmp.name}"]
            + ["--width", "1600", "--height", "1000", "--exit-with-session", str(inside)],
            env={
                **os.environ,
                **(extra_env or {}),
                "GDK_BACKEND": "x11",
                "TAURI_AUTOMATION": "true",
                "TAURI_WEBVIEW_AUTOMATION": "true",
            },
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        try:
            session.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            print(f"gave up after {timeout / 60:.0f} minutes")
        finally:
            try:
                os.killpg(session.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        text = out.read_text() if out.exists() else ""
        code = tmp / "exit"
        passed = code.exists() and code.read_text().strip() == "0"
        if not passed and log.exists():
            lines = [l for l in log.read_text().splitlines() if "[video-server]" not in l]
            print("\n".join(lines[-15:]), file=sys.stderr)
        return passed, text
