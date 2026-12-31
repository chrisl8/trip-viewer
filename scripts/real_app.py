"""Drives a real build of the app for the tests in this folder.

Linux only. The app runs in a virtual display of its own, so nothing appears on
the desktop, and in the sandbox of test-data.sh, so it can't reach real data.
"""

import json
import os
import shlex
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


class Browser:
    """The app, started by WebKitWebDriver. Use it with `with`."""

    def __init__(self, app, port):
        self.looked_for = None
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
        # Quitting the driver closes the app.
        self.driver.terminate()
        self.driver.wait()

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
            with urllib.request.urlopen(request, timeout=120) as response:
                return json.load(response)["value"]
        except urllib.error.HTTPError as e:
            sys.exit(f"{path} failed: {e.read().decode()[:500]}\nlast looked for: {self.looked_for}")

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


def build(app=None):
    """The app to test: the one given, or a new build of this checkout."""
    for tool in ("kwin_wayland", "WebKitWebDriver", "dbus-run-session"):
        if not shutil.which(tool):
            sys.exit(f"{tool} is missing")
    if not app:
        command = ["npx", "tauri", "build", "--debug", "--no-bundle"]
        subprocess.run(command, cwd=REPO, check=True)
        app = REPO / "src-tauri/target/debug/tripviewer"
    return Path(app).resolve(strict=True)


def run_in_display(script, args, app, sandbox_args, extra_env=None, limits=(), timeout=240):
    """Runs `script --inside <launcher> <args>` in a virtual display, where the
    launcher starts the app with these arguments of `test-data.sh app`. `limits`
    are systemd settings such as CPUQuota=200%, for the app only. Returns whether
    it passed, and what it printed."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        launcher, inside, log, out = (tmp / n for n in ("launch", "inside", "log", "out"))
        launch = shlex.join(["bash", str(TEST_DATA), "app", *sandbox_args, "--", str(app)])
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
        # kwin splits a command with arguments itself, so give it a script.
        command = shlex.join(
            ["python3", str(Path(script).resolve()), "--inside", str(launcher), *args]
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
