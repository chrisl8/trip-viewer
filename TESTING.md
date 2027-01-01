# Testing

What to test, and when. Commands and details of the app tests are in [CLAUDE.md](CLAUDE.md), and the release steps in [RELEASING.md](RELEASING.md). Contributors only need the parts that don't use the maintainer's footage or Mac, and should say what they couldn't test.

## When you change code

**Fixing a bug:** first write a test that fails because of the bug, and see it fail. Then fix it. Keep the test. If no test can catch it, say why in the commit.

**Use the cheapest test that can catch the mistake:** a Rust or frontend test first, and the real app only for what those can't see, such as a dialog that closes too early.

**New or changed code needs these:**

| What you change | Add or update |
|---|---|
| Logic in Rust or TypeScript | A test next to the code. In the frontend, put rules in a function in `src/utils/` so they can be tested without the page |
| What a scan, delete, merge or import does to trips, tags, routes or timelapses | A test of the case, and if it is a new kind of change, a step or a check in `src-tauri/src/db/rescan_tests.rs` |
| Anything that deletes or replaces a file | A test that it refuses when the file may be the only copy. For timelapses, ask `coverage::may_hold_only_copy` |
| A database migration | A test that starts with data from the version before and checks that all of it is still there |
| A dialog or button for imports, deletes, merges or exports | A step in `scripts/library-test.py`, including what the user is told at the end |
| The player, seeking, or how video files are served | A test in `SyncEngine.test.ts` if it is a rule, and a step or check in `scripts/playback-test.py` if it needs real video |
| A new camera or file format | A test with a real filename, and with a small made-up file for the decoder. Never commit real footage |
| A new command for the page | Nothing: a test in `lib.rs` checks that every command the page calls is registered |

If something can't be tested yet, add it to [Gaps](#gaps).

## Before every push

These take about a minute when little has changed. All must pass, without new warnings:

```bash
npm run build && npm test
cargo clippy --manifest-path src-tauri/Cargo.toml -- -W clippy::all -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

CI uses the newest Rust, which can have new warnings. Run `rustup update` if it is older here.

**Also run the app test for what you changed** (Linux, needs the private footage):

| Changed | Run |
|---|---|
| `import/`, `export/`, `deletion.rs`, `issues.rs`, `tags/commands.rs`, `trips/`, `db/segments.rs`, `db/trip_changes.rs`, `db/migrations/`, or their dialogs | `python3 scripts/library-test.py`, about a minute |
| `src/engine/`, `src/components/video/`, `video_server.rs`, `hidden_tracks.rs`, `test_disk.rs` | `python3 scripts/playback-test.py`, about 5 minutes |
| `db/segments.rs`, `db/trip_changes.rs`, `trips/merge.rs`, `tags/commands.rs` | `RESCAN_SEEDS=5000 cargo test --manifest-path src-tauri/Cargo.toml random_changes`, about 40 seconds |
| `repair.rs`, `avi.rs`, or ffmpeg commands in `timelapse/` and `trips/merge.rs` | Their ignored tests with real files. The comment on each test says what it needs |

Only Markdown changed? Then none of this is needed.

**Before merging a pull request**, or a branch that changes Rust code, also run `bash scripts/mac-test.sh <ref>`, because CI has no Mac.

## Before a release

1. `Build and test` is green on `main`.
2. `npm run release` runs the Mac tests and `library-test.py`, and stops if one fails.
3. Run `python3 scripts/playback-test.py` yourself. It isn't part of `npm run release` yet, because bugs 3 and 5 in [KNOWN_BUGS.md](KNOWN_BUGS.md) make it fail now and then. If it fails, run it again, and only go on if the failure is one of those two.
4. Open a copy of a library made by the last release with the new build. Check that trips, tags, places and timelapses are all still there.
5. Try the finished files of the draft release, not a debug build. At least the AppImage and the Flatpak: open a library, play a trip, go fullscreen, import a card. Say in the release notes what wasn't tried.
6. Write down for 3 to 5 what was done and on which system. "Not tested" is a fine answer. Silence isn't.

## Gaps

What no test covers yet, in the order to add them:

1. Updating a library made by an older release. Step 4 above is done by hand until then.
2. The finished AppImage and Flatpak. Step 5 is done by hand until then.
3. The real app on Windows and macOS.
4. Making timelapses in the real app.
5. A full disk, an app that is killed during an import, and a card that is pulled out.
6. Renamed or moved files in `rescan_tests.rs`.
