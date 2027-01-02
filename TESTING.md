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
| A database migration, or how clips and trips get their ids | A test that starts with data from the version before and checks that all of it is still there. If the change adds something users can store, have `make_library` in `scripts/update-test.py` store it and `what_is_in` compare it |
| A dialog or button for imports, deletes, merges or exports | A step in `scripts/library-test.py`, including what the user is told at the end |
| The player, seeking, or how video files are served | A test in `SyncEngine.test.ts` if it is a rule, and a step or check in `scripts/playback-test.py` if it needs real video |
| A new camera or file format | A test with a real filename, and with a small made-up file for the decoder. Never commit real footage |
| Anything that starts a program of the computer | Start it with `outside_program::command`, and test it in the AppImage (`scripts/package-test.py`), whose libraries such programs can't use |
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
| `migration_v2.rs`, `restore_lost.rs`, `db/`, `scan/`, `paths.rs`, `app_settings.rs`, `startup.rs`, `model.rs` | `python3 scripts/update-test.py`, about a minute |
| `src/engine/`, `src/components/video/`, `video_server.rs`, `hidden_tracks.rs`, `test_disk.rs` | `python3 scripts/playback-test.py`, about 7 minutes |
| `db/segments.rs`, `db/trip_changes.rs`, `trips/merge.rs`, `tags/commands.rs` | `RESCAN_SEEDS=5000 cargo test --manifest-path src-tauri/Cargo.toml random_changes`, about 40 seconds |
| `flatpak/`, `flatpak.rs`, `file_window.rs`, `outside_program.rs`, `linux_media_env.rs`, `video_display.rs`, the `bundle` part of `tauri.conf.json`, `scripts/ci-linux-deps.sh`, `scripts/ci-libpulse.sh` | Build both with `bash scripts/build-appimage.sh` and `bash flatpak/build.sh`, then `python3 scripts/package-test.py <both files>` |
| ffmpeg commands in `export/` | `cargo test export::` also with an old ffmpeg: `TEST_FFMPEG=<path>` chooses it. Version 8 has bugs in lists of files that 9.1 doesn't |
| `repair.rs`, `avi.rs`, or ffmpeg commands in `timelapse/` and `trips/merge.rs` | Their ignored tests with real files. The comment on each test says what it needs |

Only Markdown changed? Then none of this is needed.

**Before merging a pull request**, or a branch that changes Rust code, also run `bash scripts/mac-test.sh <ref>`, because CI has no Mac.

## Before a release

1. `Build and test` is green on `main`.
2. `npm run release` runs the Mac tests, `library-test.py` and `update-test.py`, and stops if one fails.
3. Run `python3 scripts/playback-test.py` yourself. It isn't part of `npm run release` yet. If it fails, find out why before going on.
4. Test the finished files of the draft release, not a debug build: `python3 scripts/package-test.py vX.Y.Z` for the AppImage and the Flatpak, about 4 minutes. They bring libraries of their own, so they can break while everything else passes. Say in the release notes what wasn't tried, such as the Windows and Mac files.
5. Write down for 3 and 4 what was done and on which system. "Not tested" is a fine answer. Silence isn't.

After publishing a release, add it to `RELEASES` in `scripts/update-test.py`, as the comment there says.

## Gaps

What no test covers yet, in the order to add them:

1. The real app on Windows and macOS.
2. Making timelapses in the real app, and checking the result.
3. A full disk, an app that is killed during an import, and a card that is pulled out.
4. Renamed or moved files in `rescan_tests.rs`.
5. Updating a library of another camera, or one without a `Videos` folder. `update-test.py` uses one Wolf Box drive.
6. How a finished package opens on other Linux systems and graphics cards. `package-test.py` only uses the maintainer's computer, and there the Flatpak's file windows are GTK's, with a stand-in for the desktop's document portal.
