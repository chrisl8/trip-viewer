"""Drives a real build of the app for the tests in this folder.

Linux only. The app runs in a virtual display of its own, so nothing appears on
the desktop, and in the sandbox of test-data.sh, so it can't reach real data.
"""

import atexit
import fcntl
import hashlib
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


CACHE = Path.home() / ".cache/trip-viewer-tests"
FLATPAK_ID = "io.github.chrisl8.trip_viewer"
# WebKitWebDriver has to be about as old as the app's WebKit, and an AppImage
# brings the one of Ubuntu 22.04, where it is built. If Ubuntu updates it a lot,
# the app stops answering: then take the version that is in `apt-cache show
# webkit2gtk-driver` on 22.04. Launchpad keeps the old ones.
OLD_DRIVER = "webkit2gtk-driver_2.50.4-0ubuntu0.22.04.1_amd64.deb"
OLD_DRIVER_SHA256 = "c8411fe633da9fc499d93aebbd33125a6cc6ede54e418bfcc01072ee2449d256"
# Set while testing an AppImage: the driver to use.
DRIVER = "TRIPVIEWER_TEST_DRIVER"
# Also set then: the file that gets the address of a link the app opens.
OPENED_LINK = "TRIPVIEWER_TEST_LINK"
# A Flatpak uses Wayland if this is set. xdotool, which types into the system's
# own windows, needs X11.
WAYLAND = "TRIPVIEWER_TEST_WAYLAND"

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
        self.driver = subprocess.Popen(
            [os.environ.get(DRIVER, "WebKitWebDriver"), f"--port={port}"]
        )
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
        find = ["xdotool", "search", "--onlyvisible", "--name", f"^{title}$"]

        def windows():
            return subprocess.run(find, stdout=subprocess.PIPE, text=True).stdout.split()

        def wait_until(is_open):
            for _ in range(50):
                if bool(windows()) == is_open:
                    return True
                time.sleep(0.1)
            return False

        if not wait_until(True):
            sys.exit(f"the window '{title}' didn't open")
        time.sleep(1)  # It selects its suggested name a moment later.
        # Otherwise the desktop may show it behind the app.
        parent = subprocess.run(
            ["xprop", "-id", windows()[-1], "WM_TRANSIENT_FOR"], stdout=subprocess.PIPE, text=True
        ).stdout
        if "window id" not in parent:
            sys.exit(f"the window '{title}' doesn't belong to the app's window")
        for _ in range(3):
            # A Flatpak's is from another program, and may not get the keyboard.
            subprocess.run(["xdotool", "windowfocus", "--sync", windows()[-1]], check=True)
            keys = (["key", "ctrl+a"], ["type", "--delay", "20", str(path)], ["key", "Return"])
            for command in keys:
                subprocess.run(["xdotool", *command], check=True)
            if wait_until(False):
                return
        sys.exit(f"the window '{title}' didn't close")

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


def dbus_session(folder, services=()):
    """The start of a command that gives a program a D-Bus of its own. Nothing but
    these services can be started through it. With the desktop's own list, a file
    window started the real Nextcloud client, which then kept running."""
    allowed = folder / "services"
    allowed.mkdir()
    for name in services:
        file = Path("/usr/share/dbus-1/services", f"{name}.service")
        # Without systemd, which would start it on the real desktop.
        lines = file.read_text().splitlines()
        text = "\n".join(l for l in lines if not l.startswith("SystemdService="))
        (allowed / file.name).write_text(text + "\n")
    config = folder / "dbus.conf"
    config.write_text(
        "<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen>"
        f"<servicedir>{allowed}</servicedir>"
        '<policy context="default"><allow send_destination="*" eavesdrop="true"/>'
        '<allow eavesdrop="true"/><allow own="*"/></policy></busconfig>\n'
    )
    return ["dbus-run-session", f"--config-file={config}", "--"]


def write_program(path, text):
    path.write_text(f"#!/usr/bin/env bash\nset -euo pipefail\n{text}\n")
    path.chmod(0o755)
    return path


def old_driver():
    """Ubuntu 22.04's WebKitWebDriver, downloaded once."""
    folder = CACHE / OLD_DRIVER.removesuffix(".deb")
    driver = folder / "usr/bin/WebKitWebDriver"
    if driver.exists():
        return driver
    url = f"https://launchpad.net/ubuntu/+archive/primary/+files/{OLD_DRIVER}"
    print(f"downloading {OLD_DRIVER}", flush=True)
    with urllib.request.urlopen(url, timeout=60) as response:
        package = response.read()
    if hashlib.sha256(package).hexdigest() != OLD_DRIVER_SHA256:
        sys.exit(f"{url} isn't the expected file")
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "package.deb").write_bytes(package)
    # bsdtar reads the package, and the archive inside it.
    inner = subprocess.run(
        ["bsdtar", "-xOf", "package.deb", "data.tar.*"],
        cwd=folder, check=True, stdout=subprocess.PIPE,
    )
    subprocess.run(["bsdtar", "-xf", "-"], cwd=folder, check=True, input=inner.stdout)
    return driver


def unpack_appimage(image, folder):
    """A program that starts a finished AppImage. The sandbox can't mount it, so
    it is unpacked, and told what it would know if it were mounted."""
    image.chmod(image.stat().st_mode | 0o100)  # Downloads aren't executable.
    subprocess.run(
        [image, "--appimage-extract"],
        cwd=folder,
        env={**os.environ, "APPIMAGELAUNCHER_DISABLE": "1"},
        stdout=subprocess.DEVNULL,
        check=True,
    )
    root = folder / "squashfs-root"
    # Only for the driver. In LD_LIBRARY_PATH, every program it starts would get
    # these libraries, and even bash doesn't run with them.
    libraries = f"{root}/usr/lib:{root}/usr/lib/x86_64-linux-gnu"
    loader = ["/lib64/ld-linux-x86-64.so.2", "--library-path", libraries, str(old_driver())]
    driver = write_program(folder / "driver", f'exec {shlex.join(loader)} "$@"')
    os.environ[DRIVER] = str(driver)
    # It comes with an xdg-open, so replace that, or links open on the desktop.
    link = folder / "link"
    (root / "usr/bin/xdg-open").unlink(missing_ok=True)
    write_program(root / "usr/bin/xdg-open", f'echo "$1" > {shlex.quote(str(link))}')
    os.environ[OPENED_LINK] = str(link)
    return write_program(
        folder / "app",
        f"export APPIMAGE={shlex.quote(str(image))} APPDIR={shlex.quote(str(root))}\n"
        'exec "$APPDIR/AppRun" "$@"',
    )


def install_flatpak(bundle, folder):
    """A program that starts a finished Flatpak. It is installed into a folder of
    its own, so an installed Trip Viewer and its settings stay as they are."""
    config = folder / "config/installations.d"
    config.mkdir(parents=True)
    runtimes = Path.home() / ".local/share/flatpak"
    (config / "user.conf").write_text(f'[Installation "user-runtimes"]\nPath={runtimes}\n')
    places = {
        "FLATPAK_CONFIG_DIR": str(config.parent),
        "FLATPAK_USER_DIR": str(folder / "installed"),
    }
    install = ["flatpak", "install", "--user", "--noninteractive", "--no-deps", str(bundle)]
    subprocess.run(
        install, env={**os.environ, **places}, stdout=subprocess.DEVNULL, check=True
    )
    services = ["portal.Desktop", "impl.portal.desktop.gtk"]  # Trash and file windows.
    services += ["portal.Flatpak"]  # Loads pictures, such as icons.
    session = dbus_session(folder, [f"org.freedesktop.{name}" for name in services])
    fake = REPO / "scripts/fake_documents.py"
    (folder / "services/org.freedesktop.portal.Documents.service").write_text(
        "[D-BUS Service]\nName=org.freedesktop.portal.Documents\n"
        f"Exec=/usr/bin/python3 {shlex.quote(str(fake))} {FLATPAK_ID}\n"
    )
    settings = shlex.join(f"{name}={value}" for name, value in places.items())
    data = Path.home() / ".var/app" / FLATPAK_ID
    data.mkdir(parents=True, exist_ok=True)
    # test-data.sh made the profile, whose folders are named as in a Flatpak's
    # own folder. The second D-Bus and the empty runtime folder are for the
    # desktop's part of the sandbox, which moves files to the trash: it must see
    # the same files as the app, and stay away from the real desktop's.
    return write_program(
        folder / "app",
        f"export {settings}\n"
        # So that file windows are GTK's, whatever the desktop is.
        "export XDG_CURRENT_DESKTOP=GNOME\n"
        # It only gets X11 where there is no Wayland.
        f"if [[ ${{{WAYLAND}:-}} ]]; then export GDK_BACKEND=wayland\n"
        "else unset WAYLAND_DISPLAY; fi\n"
        "box=()\n"
        'for shared in "$XDG_RUNTIME_DIR"/{pulse/native,"${WAYLAND_DISPLAY:-none}"} "${XAUTHORITY:-}"; do\n'
        '  [[ ! -e $shared ]] || box+=(--bind "$shared" "$shared")\n'
        "done\n"
        f'exec bwrap --dev-bind / / --bind "${{XDG_DATA_HOME%/data}}" {shlex.quote(str(data))} \\\n'
        '  --perms 0700 --tmpfs "$XDG_RUNTIME_DIR" "${box[@]}" \\\n'
        f'  {shlex.join(session)} flatpak run --user {FLATPAK_ID} "$@"',
    )


def build(app=None):
    """The app to test: the one given, or a new build of this checkout. An
    AppImage or a Flatpak works too."""
    for tool in ("kwin_wayland", "WebKitWebDriver", "dbus-run-session", "xdotool", "xprop", "ffprobe"):
        if not shutil.which(tool):
            sys.exit(f"{tool} is missing")
    if not app:
        command = ["npx", "tauri", "build", "--debug", "--no-bundle"]
        subprocess.run(command, cwd=REPO, check=True)
        app = REPO / "src-tauri/target/debug/tripviewer"
    app = Path(app).resolve(strict=True)
    prepare = {".AppImage": unpack_appimage, ".flatpak": install_flatpak}.get(app.suffix)
    if not prepare:
        return app
    folder = Path(tempfile.mkdtemp(prefix="tripviewer-package-"))
    atexit.register(shutil.rmtree, folder, ignore_errors=True)
    return prepare(app, folder)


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
            [*dbus_session(tmp), "kwin_wayland", "--virtual", "--xwayland"]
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
