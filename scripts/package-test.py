#!/usr/bin/env python3
"""Tests the finished AppImage and Flatpak, which bring libraries of their own.

    python3 scripts/package-test.py v1.2.3     test the files of this release, also a draft
    python3 scripts/package-test.py <file>...  test these files instead

Linux only, and only where the private test footage is (see test-data.sh). Each
file goes through library-test.py and the "full speed" run of playback-test.py,
which takes about two minutes. To test the files before there is a draft, build
them with scripts/build-appimage.sh and flatpak/build.sh.

The Flatpak is installed in a temporary folder, so an installed Trip Viewer
stays as it is, but the GNOME runtime it needs must be installed for this user.
"""

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
TESTS = (["library-test.py"], ["playback-test.py", "--only", "full speed"])


def download(tag, folder):
    command = ["gh", "release", "download", tag, "--repo", "chrisl8/trip-viewer", "--dir", folder]
    subprocess.run([*command, "--pattern", "*.AppImage", "--pattern", "*.flatpak"], check=True)
    files = sorted(Path(folder).iterdir())
    if {f.suffix for f in files} != {".AppImage", ".flatpak"}:
        sys.exit(f"{tag} should have an AppImage and a Flatpak, but has {[f.name for f in files]}")
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("what", nargs="+", help="a release's tag, or files")
    what = parser.parse_args().what
    with tempfile.TemporaryDirectory() as folder:
        files = [Path(f) for f in what]
        if len(what) == 1 and not files[0].exists():
            files = download(what[0], folder)
        failed = []
        for file in files:
            for script, *args in TESTS:
                print(f"\n=== {file.name}: {' '.join([script, *args])}", flush=True)
                command = [sys.executable, str(SCRIPTS / script), "--app", str(file), *args]
                if subprocess.run(command).returncode:
                    failed.append(f"{file.name}: {script}")
    print("\nFAILED:\n" + "\n".join(failed) if failed else "\nALL PACKAGE CHECKS PASSED")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
