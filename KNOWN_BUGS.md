# Known bugs

Every bug we know of that isn't fixed, in the order to fix them. Last checked against the code on 2026-12-31 (`4d5f3cf`). Features and bigger playback work are in [ROADMAP.md](ROADMAP.md).

When you fix one, delete its entry and say so in the commit. Add new ones here, not in a separate list. Don't renumber: other notes may point to the numbers. Numbers 2 and 14 are fixed.

**How sure we are** is part of each entry: *reproduced* means it was seen here, *from the code* means nobody has triggered it yet, *reported* means only a user has seen it.

## First: lost data

### 1. A timelapse can lose its protection or its place after all clips were gone
- **What happens:** in two rare cases the library no longer knows which clips a timelapse shows. First, if all originals of a trip were deleted and *other* clips join that trip later, "Discard all" in a merge or a rebuild can drop the only copy of the deleted footage. Second, if a clip that a timelapse shows is deleted outside the app, in a trip without a saved route, or if a trip lost all its clips and one is imported again, video and timeline may not match.
- **How sure:** reproduced with random histories in `src-tauri/src/db/rescan_tests.rs`, which leaves these cases out. Not seen in the app.
- **Where:** `may_hold_only_copy` in `timelapse/coverage.rs` compares lengths, because the rows of deleted clips go away with the last original. A fix needs the database to remember which clips a timelapse shows.

## Second: playback

Work on 3 to 8 together, because they probably affect each other. This is step 2 of the roadmap, and it doesn't wait for issue #30. Before each try, check that nothing is compiling (`pgrep rustc`), and repeat it at least 5 times. Seen on Linux with an RTX 3080 Ti, WebKitGTK 2.54.6 and GStreamer 1.28.10. Trip seconds are for the first trip of the `short-merge` footage.

### 3. After a jump, the other cameras play on while Front is still seeking
- **What happens:** Front takes 6 seconds or more to seek, sometimes never finishes, and the others run ahead, up to 17 s.
- **How sure:** reproduced, in about every other run of `python3 scripts/playback-test.py --only "slow CPU"`, step "jump within the clip". Once in about 7 runs at full speed (4.9 s apart). With 700 MB of memory, 10 s seeks in 1 of 7 runs.
- **By hand:** limit the app with `systemd-run --user --scope -p CPUQuota=150%`, jump to second 81, play 8 s, jump to second 90.
- **Where (from the code):** probably two faults. `attachSlaveReconciler` in `src/engine/SyncEngine.ts` returns while `master.seeking`, and nothing pauses the others. The watchdog skips seeking videos too. Why the seek hangs is unknown; bug 4 may be the reason.
- **After fixing:** move "slow CPU" out of `ONLY_WHEN_ASKED` in `scripts/playback-test.py`.

### 4. The player reads whole clips as fast as it can
- **What happens:** 646 MB of Front was sent in the 6 s after a jump, for a 503 MB clip. On a slow drive that competes with the next seek, so it may make 3 and 6 worse (not tested).
- **How sure:** reproduced, about the same every time.
- **Reproduce:** in a debug build, read `http://127.0.0.1:<port>/playback-test/reads` before and after a jump. The port is in any `<video>` address.

### 5. Rear stops for data after a jump far into a clip
- **What happens:** Rear falls 1-2.5 s behind until the app moves it back. It can also stay up to 0.5 s behind, because corrections only start above that.
- **How sure:** reproduced, in up to 4 of 5 runs of `python3 scripts/playback-test.py --only "full speed"`, step "jump far into a clip". Look for `OUT OF SYNC for`; a short lag still passes the test. By hand: play from the start, then click about three quarters along the timeline.
- **App's log:** `Rear is waiting for video` about 3 s after Play, then `Moved Rear from 79.11 to 80.03 to match Front`.
- **Clue:** Front makes about 20 requests and Rear 13 in the 6 s after the jump, and none in normal play. Perhaps sound and video are far apart in the file (not checked).

### 6. After switching to 8x on a slow drive, Front stalls and the others are pulled back
- **What happens:** Front stands still for about 1.5 s, the others get 0.9 s ahead and are moved back. It recovers after 4-7 s.
- **How sure:** reproduced in 2 of 2 early runs of `python3 scripts/playback-test.py --only "slow disk"`, step "switch to 8x". Later runs also needed 4-7 s, but their logs weren't kept. To see the log when the test passes, add `print(browser.details())` at the end of `play_through`.

### 7. A restart of Front that never finishes turns off all recovery
- **What happens:** the watchdog restarts a stuck Front by pausing and playing it. If that `play()` never finishes, the watchdog, drift correction and gap handling all stay off until the user acts.
- **How sure:** from the code only. `kickStalled` in `SyncEngine.ts` sets `pauseIntentional` and clears it only when `play()` settles.

### 8. Front stalls, lost sync and a jumping GPS marker on a Linux laptop (issue #30, F12)
- **What happens:** in the v0.9.1 Flatpak, Front stalls in Original, sync is lost at 8x and worse at 16x, and the GPS marker jumps back and forth. v0.7.0 played well there. The v0.9.1 AppImage is unusable at 8x and above, with "Video seek did not complete".
- **How sure:** reported by Marcus-P (Intel graphics, 7.2 GB memory, USB hard drive). Not reproduced here, and the cause is unknown. Bugs 3, 4 and 6 look similar.
- **Idea for the marker (unproven):** `requestVideoFrameCallback` and `timeupdate` both write the playback time and can disagree. The log then says "Playback time went back".
- **Next:** fix 3 to 7, release, then ask there for another try with "Copy playback details".

### 9. Half a second of black or frozen picture between clips (issue #30, F11)
- **How sure:** reported by Marcus-P in the v0.9.1 Flatpak. It was 0.7-1.2 s before v0.9.1. Here the black part is gone.

### 10. The whole page froze (seen once)
- **What happens:** no answer for 120 s after the first jump of a fresh start, in the "no GPU decoding" run on 2026-12-31. The cause is unknown.
- **How sure:** seen once, and not again in 90 jumps, 20 fresh starts and 2 complete test sets.
- **Next:** nothing until it comes back. `scripts/real_app.py` then prints `THE APP FROZE` and a command that shows what every thread was doing.

## Third: wrong results for some cameras

### 11. VIOFO front and rear files more than 3 seconds apart aren't paired
- **What happens:** their names can be up to 5 s apart. Such a pair shows as two separate clips.
- **How sure:** reported on the VIOFO pull requests, where we promised to fix it separately. The limit is still 3 s (`SEGMENT_FUZZY_WINDOW_S` in `src-tauri/src/scan/grouping.rs`).
- **Careful:** timelapses, the check before deleting originals, and events-only imports use the same rule.

### 12. A camera can lag in a timelapse after it dropped video
- **What happens:** in one real trip, Front lost 4 s and Rear 8 s of video while the sound went on. Those cameras then lag up to about 1 s of playback at 8x for the rest of the timelapse.
- **How sure:** reproduced in one trip. Four others have similar small jumps and weren't checked.
- **Where:** the plan uses each clip's video length, but ffmpeg joins clips by their longest track. Likely fix: use the same length in both. Existing timelapses would have to be made again.

### 13. Old 70mai A410 previews stay in the library
- **What happens:** previews that v0.8.0 and earlier imported (`…F_1.MP4`, about 27 MB each) are hidden, but still take up space, and deleting their trip doesn't remove them. The user has to delete them by hand.
- **How sure:** known since the fix in v0.8.1.

## Fourth: small things, mostly quick

### 15. Folder import refusals start with "internal error:"
- **How sure:** reproduced. Choosing the library itself, for example, is an ordinary mistake and not an internal error. SD imports already have their own messages (`AppError::LibraryOnCard`); do the same for the folder checks in `src-tauri/src/import/mod.rs`.

### 16. One refused card blocks the import of the others
- **What happens:** with several cards plugged in, the import dialog can't leave one out. The user has to unplug the card that is refused.
- **How sure:** from the code.

### 17. Timelapse progress stays at 0% while the clips are being joined
- **How sure:** from the code. `prepare_concat_source` in `src-tauri/src/timelapse/ffmpeg.rs` doesn't report progress. Only long trips on slow drives should notice.

### 18. Wolf Box HEVC clips are saved as codec "unknown"
- **How sure:** reproduced. The `mp4` crate doesn't know `hvc1`. Today it only makes the playback details less exact. A fix needs a new `PROBE_VERSION`.

### 19. `DESIGN.md` describes a Linux setting that doesn't exist
- **What happens:** it says the extra cameras are off by default on Linux and turned on with `M`. No such code was found.

### 20. Upgrading Tauri doesn't start the updater check
- **What happens:** `verify-dry-run.yml` doesn't watch `package-lock.json`, so after an upgrade it has to be started by hand.

### 21. The AppImage needs 4 seconds to start playing the first trip (issue #30, F06)
- **What happens:** after Play, nothing moves for about 4 s, and nothing says why. Later starts and jumps are quick. The Flatpak and a debug build take 0.3 s or less.
- **How sure:** reproduced every time with `python3 scripts/playback-test.py --app <AppImage> --only "full speed"`, which prints the time. Marcus-P reported it too. The cause is unknown.
- **After fixing:** lower `MAX_START_S` in `scripts/playback-test.py`.

### 22. The Flatpak crashes if the desktop can't pass on the file you chose
- **What happens:** after choosing a file or folder, the app quits. The dialog library (`rfd` 0.16, `get_result` in its GTK part) reads a file name that isn't there.
- **How sure:** reproduced only in a sandbox without the desktop's document portal. A normal desktop has one.

## Waiting for more information

- **Silent playback at the start (issue #30, F01):** reported once, on a source build of v0.8.0. The volume was at zero and raising it helped. It didn't come back.

## Known limits we don't plan to fix

- **Choppy AppImage on newer Linux systems:** it carries an older WebKitGTK. Recommend the Flatpak. See [LINUX_DEV_SETUP.md](LINUX_DEV_SETUP.md).
- **If the front camera's file won't load,** the other cameras show a picture but can't play, because Front sets the timing.
- **Play right before a clip's end,** within about 1.5 s and after a jump there, sometimes restarts all cameras at 0:00. WebKitGTK does this by itself.
- **Double-clicking the route** to zoom the map also jumps to that place in the video.
- **Clips kept on the card** are copied again by the next import, and ones deleted from the library come back.
- **A damaged GM recording** could end with a piece of another one if both have the same video settings. Never seen in a real clip.

## Fixed on `main`, not released yet

So nobody looks for these again. They affect v0.9.1 and earlier:

- Slow playback after a jump near the start of a Wolf Box clip (a43fbe7)
- Short rear clips restarting at 0:00 (1680fbe)
- Much too short videos from damaged GM recordings, and making them again (b949f28, 066af59). supett (#7) is waiting for this release.
- Black Flatpak window on computers with web fonts (951c0bc)
- Trips that came apart when earlier clips were imported, leaving their timelapses behind (34fa8e7)
- The same when a trip's first clip was deleted, which also undid merges by hand
- Merging with "Discard all" and rebuilding could destroy the only copy of deleted originals, if only some of a trip's originals were deleted
- The "Merge complete" summary never appeared
- The Miltona "Export GPS debug" button always failed
- Updating from 0.2 or 0.3 lost the tags of every clip that wasn't started by the front camera, and undid merges by hand. For people who already updated with 0.4.2 to 0.9.1, the app brings them back once from the old database in its data folder, `tripviewer-before-0.4.db` (`restore_lost.rs`). A trip stays apart if its clips or timelapses changed since
- In the AppImage, timelapses, exports, merging timelapses and links failed on systems with newer libraries, such as an up-to-date Arch Linux, because other programs got the AppImage's libraries (`outside_program.rs`)
- Import progress window that never closes after a very quick import (4d5f3cf)
