# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
# Development (hot-reload, ~10s incremental Rust builds)
npm run tauri dev

# Production build (creates NSIS installer at src-tauri/target/release/bundle/nsis/)
npm run tauri build

# Type-check TypeScript
npx tsc --noEmit

# Frontend tests (vitest; tests are colocated as *.test.ts)
npm test
npx vitest run src/utils/speedCurve.test.ts   # single file

# Cut a release (see RELEASING.md)
npm run release

# Rust tests (35+ unit tests, mostly in src-tauri/src/import/ and src-tauri/src/scan/)
cargo test --manifest-path src-tauri/Cargo.toml

# Run a single Rust test (example)
cargo test --manifest-path src-tauri/Cargo.toml test_copy_and_hash_matches_hash_file

# Clippy (should be zero warnings — enforce this)
cargo clippy --manifest-path src-tauri/Cargo.toml -- -W clippy::all
```

`.github/workflows/ci.yml` runs these checks on Windows and Linux for every push to `main` and every PR, with clippy warnings as errors. macOS isn't in CI. `npm run release` runs `scripts/mac-test.sh` on the maintainer's own Mac. Maintainers should also run it before merging a PR, if `git config tripviewer.mac` is set or this is a Mac. Contributors don't need a Mac: skip it and say macOS wasn't tested.

## Rules for tests

**Read [TESTING.md](TESTING.md) before you change code, push or release.** It says which tests each kind of change needs, and what has to pass before a push and before a release. In short: a bug fix starts with a test that fails, and nothing is pushed before the checks there have passed. Say what you didn't test.

## Testing playback in the real app

`cargo test` and `npm test` never open the app or play a video. After changing anything playback depends on (`src/engine/`, `src/components/video/`, `video_server.rs`, `hidden_tracks.rs`, `test_disk.rs`), and before a release, run this on the maintainer's machine:

```bash
python3 scripts/playback-test.py                  # build this checkout and test it, about 7 minutes
python3 scripts/playback-test.py --app <binary>   # test a finished build
python3 scripts/playback-test.py --only "slow disk"  # one run; "full speed" is the quickest check
```

It plays a real Wolf Box trip in a virtual display, shows it fullscreen, jumps around in it, switches to the timelapses, and fails if a camera plays too slowly or the cameras drift apart. A fast computer hides wasted work, so it also fails if the player asks for too many parts of a file or reads too much of it, and then plays the trip again from a pretend slow hard drive, with little memory, without video decoding on the graphics card, and with a slow CPU. There, playback may struggle after a jump but must recover. The counts and the slow drive (`test_disk.rs`) exist only in debug builds. It waits until other programs, such as compilers, use little of the CPU, because they make playback worse, and repeats a failed run if they were busy during it. If it fails, it prints the app's playback details. It doesn't cover Windows, macOS, integrated graphics or other cameras. Contributors can't run it, so they should say that playback wasn't tested.

## Testing imports, deletes, merges and exports in the real app

After changing `import/`, `export/`, `deletion.rs`, `trips/merge.rs`, `db/trip_changes.rs`, or the dialogs for these, and before a release, run this too. It has the same limits as the playback test:

```bash
python3 scripts/library-test.py                   # build this checkout and test it, about a minute
```

It imports a card (cancelled, kept on the card, with an unreadable clip, then deleted from the card), deletes a trip and a trip's originals, imports only events and then the rest of the drive, merges two trips with finished timelapses, cancels an export, exports a clip and GM's surround view and compares their pictures with the originals, restarts the app, and compares every file on the card, in the library and in the trash with what should be there. Several checkouts can test at the same time: the playback test waits for its turn. Both tests share `scripts/real_app.py`, which finds page elements by their text, so changing a button's text can break them.

## Testing updates from old releases in the real app

After changing `db/`, `migration_v2.rs`, `scan/` or how ids are made, and before a release, run this too. It has the same limits:

```bash
python3 scripts/update-test.py                    # build this checkout and test it, about a minute
```

It downloads five old releases once (into `~/.cache/trip-viewer-tests`), lets each make a library with tags, a place, timelapses, a merge and a deleted clip, opens it with this version, and compares everything in the database and every file. One more library goes through 0.9.1 first, which loses tags that this version must bring back. It found that updating from 0.2 or 0.3 lost the tags of every clip that wasn't started by the front camera.

## Testing the finished AppImage and Flatpak

The tests above use a debug build with this computer's libraries. Before a release, run the library test and one playback run on the finished files too:

```bash
python3 scripts/package-test.py v1.2.3            # a release, also a draft, about 4 minutes
bash scripts/build-appimage.sh                    # builds the AppImage as GitHub does (podman)
bash flatpak/build.sh                             # builds the Flatpak
python3 scripts/package-test.py <file>...         # test those instead
```

`library-test.py` and `playback-test.py` also take such a file with `--app`. It found that no timelapse, export or link worked in the AppImage on an up-to-date Arch Linux. All app tests run on a D-Bus of their own that may only start the programs `dbus_session` in `scripts/real_app.py` lists: with the desktop's list, they once started real Nextcloud clients.

## Testing with real footage

The maintainer's machine has a private set of real footage. Before asking the maintainer to test something by hand, test it yourself with `scripts/test-data.sh` (Linux only; contributors won't have the footage). It builds fake SD cards and archives, and runs the app on them in a sandbox that hides real archives and settings:

```bash
bash scripts/test-data.sh help                                  # all options
bash scripts/test-data.sh list                                  # what footage there is
bash scripts/test-data.sh card wolf short-merge photos          # a card to import
bash scripts/test-data.sh archive fresh                         # an empty archive
bash scripts/test-data.sh app fresh --card wolf                 # "Import from SD" finds the card
bash scripts/test-data.sh archive done event-day --processed    # scans and timelapses finished
bash scripts/test-data.sh clean wolf                            # remove what you built
```

Start with `short-merge`; use `long-drive` (4 hours) only for long jobs. The `README.md` next to the footage says what each set covers. Never test on the real archive or the master footage, and never commit, publish or upload any of it. Still ask the maintainer to check a real camera's behavior after an import, and how smooth playback looks.

## Architecture

Trip Viewer is a **Tauri v2** desktop app: Rust backend (`src-tauri/src/`) communicates with a React/TypeScript frontend (`src/`) via Tauri commands and events. Targets Windows (NSIS installer) and Linux (Flatpak and AppImage). Windows is the primary development platform; the Linux port relies on WebKitGTK 4.1 and GStreamer for video rendering.

### Rust backend module map

- **`scan/`** — folder scanner. Parses Wolf Box filenames (`YYYY_MM_DD_HHMMSS_EE_C.MP4`), fuzzy-matches triplets within a 3-second window (5 for VIOFO, see `fuzzy_window_s`), merges segments into trips with a 120s gap threshold. Uses `rayon` for parallel metadata probing.
- **`gps/`** — custom binary parser for the **ShenShu MetaData format** used by Wolf Box firmware. This was reverse-engineered — no upstream spec exists. Decodes NMEA DDMM.MMMM coordinates from the `gpmd` track. Other brands have their own decoders here. Read clips through `extract_for_kind` / `extract_clips`, which use the per-clip cache in `cache.rs` (`<archive>/.tripviewer/gps_cache.db`, safe to delete); bump `CACHE_VERSION` or `GPS_PARSER_VERSION` when a decoder's output changes. `trip_gps` in the main database is not a cache: it can be the only copy once originals are deleted.
- **`metadata/`** — MP4 probe using the `mp4` crate (pure Rust, **no ffprobe dependency** — this is a locked decision, see DESIGN.md). Scans reuse results from `cache.rs` (`<archive>/.tripviewer/metadata_cache.db`, safe to delete); bump its `PROBE_VERSION` when the probe's output changes.
- **`import/`** — SD card import pipeline (11 submodules). **Safety-critical**: files are SHA-256 hashed during copy, re-hashed on the destination, and the source is only wiped after every file is verified. See "Import pipeline invariants" below.
- **`timelapse/`** — background ffmpeg-driven pre-render pipeline that produces 8x / 16x / 60x fast-playback MP4s per (trip, tier, channel). ffmpeg is an opt-in user dependency (configured via the `settings` table, not bundled). NVENC + NVDEC path is used when available; see `ffmpeg.rs::apply_input_flags`. **Event-detection thresholds for the variable-speed 16x/60x tiers live in `events.rs` — see that module's top-of-file doc comment for how to verify the slowdown behavior after a run and how to tune thresholds.**
- **`db/`** — per-archive SQLite (`rusqlite` + `rusqlite_migration`; SQL in `db/migrations/NNNN_*.sql`, add new numbered files). The DB lives at `<archive_root>/.tripviewer/tripviewer.db` so metadata travels with the drive. **Path columns are stored relative to the archive root**; always convert via `crate::paths`, never store absolute paths.
- **`db/trip_changes.rs`** — a trip's id comes from its first clip, so importing earlier clips would give it a new one. Deleting the first clip would too. This keeps the old id (as a row in `manual_trip_merges`), combines trips that become one, and moves timelapse curves and saved routes to where their footage is now. It leaves a timelapse alone if it may be the last copy. Call `before_removing` before removing clips anywhere, and then `remove_clip`, which keeps an empty row (a tombstone) if the trip has a finished timelapse. Those rows are the only record that a timelapse shows footage which is gone, so never delete them while it exists.
- **`archive.rs`** — `ArchiveSlot` holds the currently-open archive's `DbHandle` (or `None` = empty state). Switching archives swaps the slot; in-flight workers keep their old `Arc` handle and finish against the old DB. `migration_v2.rs` moves the legacy `app_data_dir` DB into the archive; `startup.rs` runs heavy startup work (GPS backfill, stale-job recovery) on a background thread behind a frontend splash (`startup:*` events).
- **`scans/`** — post-import video analysis. Each `Scan` (audio RMS, stationary GPS, place matching, coverage…) emits descriptive tags persisted via `tags/` and shown in timeline bands and the Manage tab. Distinct from `scan/` (folder scanner).
- **`trips/`** — manual trip merge (`merge.rs`). Merges are recorded in `manual_trip_merges` so they survive a rescan; it hard-blocks merges that would lose archive-only data. Also see `places/` and `tags/`.
- **`video_server.rs`** — localhost HTTP Range server used for `<video>` on Linux/macOS (WebKitGTK/WKWebView can't play `asset://`). Windows uses Tauri's asset protocol.
- **`hidden_tracks.rs`** — hides tracks that aren't video or sound from the player, in the bytes `video_server.rs` sends and never on disk. A Wolf Box stamps its GPS entries with the wrong times, which made playback crawl after a seek on Linux.
- **`video_display.rs`** — Linux video display settings. Turns saved choices into WebKit environment variables at the top of `main` (via `linux_media_env.rs`), so changes need a restart. A variable the user set always wins, and an unconfirmed change reverts on the next start. Don't tell users to set the WebKit variables themselves; extend this instead.
- **`repair.rs`** — makes a Wolf Box clip playable that was cut off by pulled power or card, by writing the missing MP4 index. The unfinished file format is described at the top. After changing it, run the ignored tests (`cargo test --manifest-path src-tauri/Cargo.toml repair:: -- --include-ignored`), which compare against real clips.
- **`restore_lost.rs`** — before a scan, brings back once the tags and merges that 0.4.0 to 0.9.1 lost when updating from 0.2 or 0.3, from `tripviewer-before-0.4.db` in the app's data folder. It must never undo what the user did since.
- **`avi.rs`** — makes an MP4 of a GM Surround Vision Recorder's AVI (H.264) without re-encoding or ffmpeg, compares every frame, and stores the AVI's SHA-256 in the MP4. After changing it, run the ignored test on the real clips (`AVI_CLIPS` and `AVI_OUT`, see the test).
- **`avi_originals.rs`** — lists and removes the kept AVIs. An AVI belongs to a video only if its SHA-256 matches the one in the MP4, never by name alone. An AVI is only removed if its MP4 has every frame. `remake` replaces the too-short MP4s of v0.9.1, which carry an older mark (`avi::OLD_SOURCE`). `deletion::trash_files` trashes a video's AVI first, so deletes need no second step.
- **`camera_previews.rs`** — old previews of 70mai A410 clips that v0.8.0 and earlier imported. Scans hide them (`scan::is_camera_preview`). `deletion::trash_files` trashes a video's preview first, and Manage can remove all of them. A preview without a readable full video beside it may be the last copy, so it stays.
- **`window_size.rs`** — saves and restores the window's size on Linux. The window-state plugin does it elsewhere; on Wayland its size includes the title bar and shadow, so the window grew at every launch.
- **`speed_unit.rs`** — km/h or mph. "Automatic" follows the region in the system's locale, not its language, and stays with mph when there is no region.
- **`flatpak.rs`** — what differs inside a Flatpak (built by `flatpak/build.sh`): no self-update, ffmpeg from the runtime, trash through the desktop. Always delete with `flatpak::move_to_trash`, never `trash::delete`.
- **`file_window.rs`** — the system's folder and file windows on Linux. The dialog plugin's can end up behind the app there, and crash a Flatpak. The page opens all of them through `src/ipc/dialog.ts`, which uses the plugin on Windows and macOS.
- **`outside_program.rs`** — starts ffmpeg and every other program that isn't part of the app, without the library paths an AppImage sets, and without a console window on Windows. Always use its `command`, never `Command::new`. The page opens links with its `open_link`, not the opener plugin.
- **`error.rs`** — `AppError` enum with `thiserror`; implements `Serialize` for automatic JSON conversion to the frontend.

### Frontend structure

- **`App.tsx`** — sidebar (trip list, SD + folder import buttons, storage summary, version footer) plus a top tab bar (`MainNavTabs`) that switches between Player, Scan, Manage, Timelapse, optional Issues, Places, and Settings. The Issues tab only renders when there are scan errors; Places and Settings live at the right of the bar.
- **`components/video/`** — `VideoGrid`, `ChannelPanel`, `PlayerShell`. The grid renders one `<video>` per channel reported by the active segment (1 to 4). Channels are **always rendered in stable DOM order** for the dashcam's kind set; swap behavior uses CSS grid placement only. Moving them in the tree would cause React to unmount/remount the `<video>` elements and pause playback.
- **`components/import/`** — confirm dialog, progress UI, unknown files dialog, summary. Progress events stream from Rust via `window.emit()`, frontend listens with `@tauri-apps/api/event`. There are two import flows: SD-card (destructive, wipes source) and folder (non-destructive).
- **`components/manage/`** — Manage tab, player tag bar, and `ConfirmDeleteDialog`, the one confirmation every trip or clip delete goes through (rules in `utils/deletePlan.ts`). Backend counterpart: `deletion.rs`. A file that can't be trashed must keep its database row.
- **`components/timelapse/`** — Timelapse Library view, ffmpeg config modal, per-trip rebuild, scope picker (new & unfinished / retry failed / rebuild all).
- **`engine/useSyncEngine.ts`** — video sync engine. Uses `requestVideoFrameCallback` against a stable master ref (front when present, otherwise the first channel); other channels are slaved to it. Master ref is the timing master regardless of which channel is visually primary. On Linux and macOS, never set `currentTime` on a playing camera to keep it in sync: that took up to 15 s on a slow CPU. Pause the ones that are ahead instead, and start all of them together after a jump.
- **`engine/playbackLog.ts`** — the last 10 minutes of playback, in memory, for "Copy playback details" in Settings. `SyncEngine` logs what it does, and `usePlaybackRecorder` samples each camera once a second. It only records, and must never change playback. People paste it into public issues, so never log file names, paths, dates or places, or error messages that can hold a path. The backend's part is `playback_details.rs`.
- **`state/store.ts`** — Zustand store with `LibrarySlice`, `PlaybackSlice`, `ImportSlice`, plus timelapse state. `primaryChannel` controls layout but not sync.

## Locked architectural decisions (do not revisit without strong reason)

See DESIGN.md for full context. Key ones:

- **HTML5 `<video>` for playback** (not libmpv). `tauri-plugin-libmpv` is broken for multi-instance on Windows.
- **Pure Rust `mp4` crate** (not ffprobe). Bundling ffprobe adds 80 MB and triggers Defender heuristics.
- **HEVC Extension tax accepted** — app uses a `<HevcSupportGate>` startup check with Store deep-link on Windows, and an apt-install hint on Linux when GStreamer's libav plugin is missing.
- **NSIS on Windows, Flatpak and AppImage on Linux.** MSI rejected (~130 MB vs 3 MB NSIS). `.deb` skipped — AppImage bundles its own GStreamer plugins for codec-complete direct downloads. The Flatpak plays more smoothly because the GNOME runtime has a current WebKitGTK. It ships from GitHub releases, not Flathub.
- **No fullscreen API on single-click** — use double-click (conflict with play/pause expectation).

## Import pipeline invariants

The SD card import pipeline in `src-tauri/src/import/` has strict safety guarantees. Do not break these:

1. **Delete only what was imported**: the wipe deletes exactly the verified files in the manifest, never folders, camera settings, `.PreAllocFile_*` placeholders or anything else. SD imports only stage recordings and photos (`discovery::is_footage`); folder imports stage everything and never delete.
2. **Verify-before-wipe**: `wipe_source()` only runs if `manifest.iter().all(|e| e.verified)` is true, no file was unreadable, not cancelled, not read-only, and the user left "Delete from card after import" ticked (`may_delete` in `mod.rs`; the choice is remembered as `keep_clips_on_card`). A file that can't be read is skipped and listed in the summary; then nothing at all is deleted from the card. A write error, or a source that is gone, stops the import.
3. **Cancel safety**: cancel flag is checked between every file operation. Cancel during staging → source NOT wiped.
4. **Lock file with PID recovery**: `<root>/.staging/.lock` contains the PID. On startup, if the PID is dead (verified via Windows `OpenProcess`), the stale lock is reclaimed.
5. **Hash-while-copy**: single-pass SHA-256 via explicit loop (no `TeeReader` in Rust std). Destination is re-hashed independently to detect storage corruption. A copy is named `*.tvpartial` until then, so recovery never takes half a file for a clip.
6. **Sequential phases**: pre-flight → stage → wipe → distribute → unknowns → cleanup. Each source is processed fully before the next.
7. **PreAllocFiles are skipped and stay on the card** — a Wolf Box recreates about 300 of them if they're deleted.
8. **Import root adjustment**: if the user-supplied `root_path` ends in `/Videos`, the parent is used as the import root. Videos/ and Photos/ are siblings at the root.
9. **Unfinished last clip**: `import/unfinished.rs` can move the clip a Wolf Box was writing when its card was pulled to the trash. It is off by default, runs only on SD imports after files are in the library, and keeps everything if any check fails. Don't loosen the size limit: a real 253 MB unfinished clip held 64 seconds of recoverable video.
10. **AVI recordings**: a known camera's AVI goes unchanged to `AVI originals/`, and `Videos/` gets an MP4 made from it (`distribute::place_avi`). The AVI is kept if the MP4 can't be made. An MP4 that names the AVI's hash means an earlier import made it, so an AVI the user removed isn't brought back, except when recovering an interrupted import.
11. **Never import from the card the library is on**: an import would take the library's own clips and timelapses and delete them. `guard_sd_sources` checks every card before anything is touched, and one bad card refuses the whole import. Folder imports have the same check.

12. **Events only**: `import/events.rs` shortens the manifest before anything is copied, so clips that aren't chosen can't be deleted. It groups cameras with the scanner's own code. The option is never remembered, only offered when every card's camera marks events (`CameraKind::marks_events`), and the summary counts what is still on the card. When unsure, take more clips: the camera records over what stays behind.

## Video layout rules

1. Every channel reported by the active segment gets a `<ChannelPanel>` and stays mounted — hidden via CSS grid placement, not conditional rendering. Channel count is dashcam-dependent (1 for Miltona, 2 for Thinkware, 3 for Wolf Box, 3 for 70mai, up to 4 for Generic).
2. Refs are **stable per channel kind**, never swapped. The sync engine depends on this.
3. Audio follows `isMaster` prop (which tracks `primaryChannel`); sync timing is always driven by the master ref (front when the dashcam has one, otherwise the first channel).
4. On trip/segment change, `primaryChannel` resets to `null` in the store action; `VideoGrid` then sets it to the new segment's master channel.
5. GM's four surround cameras start in their own layout (`surroundLayout.ts`): front above rear, with the mirrors turned beside them. Clicking one switches to the normal layout. Only the placement and CSS change, so the `<video>` elements stay mounted.
6. Always load a video with `loadVideo` and move it with `seekVideo` (`src/utils/videoLifecycle.ts`), never by setting `src` or `currentTime`. On Linux, they keep WebKitGTK from copying whole clips to `/var/tmp`, which made cameras stop after a jump.
7. `ChannelPanel` sets a video's `src` itself, not through JSX, so it can first copy the old picture to a canvas. That canvas covers the `<video>` until the new clip has a picture; without it, every clip change is black for about a second on Linux. A picture is never held when the trip changes.

## Event system (Rust → frontend)

The import pipeline emits 5 event types via `app.emit()`. Progress events are **throttled to ~15/sec** (66ms minimum between emits) to avoid IPC saturation. See `types.rs` for payload shapes.

## Related documents

- **TIMELAPSE_ALIGNMENT_REDESIGN.md** — implemented design: per-channel timelapse alignment is playback metadata, not baked black filler; read before touching timelapse concat or player timing
- **TESTING.md** — which tests to add with new code, and what to run before a push and a release
- **KNOWN_BUGS.md** — every known unfixed bug, in the order to fix them, with steps to reproduce. Add new ones there and delete them when fixed
- **ROADMAP.md** — planned work in order, starting with playback reliability and a playback engine spike
- **DESIGN.md** — architecture decisions, ruled-out options, tech stack, feature ideas
- **RELEASING.md** — how to cut a release, version bumping, GitHub Actions workflow, SignPath code signing roadmap
- **LINUX_DEV_SETUP.md** — Linux dev environment setup (distrobox recipe for atomic distros like Bazzite/Silverblue, plus direct-install steps for Fedora/Ubuntu/Arch)
- **README.md** — user-facing documentation
