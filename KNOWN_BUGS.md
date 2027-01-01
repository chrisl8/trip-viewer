# Known bugs

Every bug we know of that isn't fixed, in the order to fix them. Last checked against the code on 2026-12-31 (`4d5f3cf`). Features and bigger playback work are in [ROADMAP.md](ROADMAP.md).

When you fix one, delete its entry and say so in the commit. Add new ones here, not in a separate list. Don't renumber: other notes may point to the numbers. Numbers 2 to 5, 7 and 14 are fixed.

**How sure we are** is part of each entry: *reproduced* means it was seen here, *from the code* means nobody has triggered it yet, *reported* means only a user has seen it.

## First: lost data

### 1. A timelapse can lose its protection or its place after all clips were gone
- **What happens:** in two rare cases the library no longer knows which clips a timelapse shows. First, if all originals of a trip were deleted and *other* clips join that trip later, "Discard all" in a merge or a rebuild can drop the only copy of the deleted footage. Second, if a clip that a timelapse shows is deleted outside the app, in a trip without a saved route, or if a trip lost all its clips and one is imported again, video and timeline may not match.
- **How sure:** reproduced with random histories in `src-tauri/src/db/rescan_tests.rs`, which leaves these cases out. Not seen in the app.
- **Where:** `may_hold_only_copy` in `timelapse/coverage.rs` compares lengths, because the rows of deleted clips go away with the last original. A fix needs the database to remember which clips a timelapse shows.

## Second: playback

Work on 6, 23 and 8 together, because they probably affect each other. This is step 2 of the roadmap, and it doesn't wait for issue #30. Before each try, check that nothing is compiling (`pgrep rustc`), and repeat it at least 5 times. Seen on Linux with an RTX 3080 Ti, WebKitGTK 2.54.6 and GStreamer 1.28.10. Trip seconds are for the first trip of the `short-merge` footage.

### 6. After switching to 8x on a slow drive, Front stalls
- **What happens:** Front stood still for about 1.5 s, and it took 4-7 s to recover.
- **How sure:** probably fixed by the two changes to jumps listed at the end, but not proven. It was reproduced in 2 of 2 early runs of `python3 scripts/playback-test.py --only "slow disk"`, step "switch to 8x". On 2027-01-01, no camera stalled in 18 switches on that slow disk. With `ed46fd8`, from before those changes, Rear stalled for up to 1.5 s in 2 of 11, and Front never did.
- **Next:** delete this if issue #30 doesn't show it in the next release.

### 23. A start that never finishes turns off all recovery
- **What happens:** if Front's `play()` never finishes after Play or a jump, the watchdog and the correction of the other cameras stay off until the user acts.
- **How sure:** from the code only. `play()` in `SyncEngine.ts` sets `startPending`, and clears it only when Front's `play()` settles. The same gap after a restart by the watchdog is fixed (`MAX_RESTART_MS`).
- **Careful:** a start can take many seconds on a slow computer, and restarting it then makes it worse.

### 8. Front stalls, lost sync and a jumping GPS marker on a Linux laptop (issue #30, F12)
- **What happens:** in the v0.9.1 Flatpak, Front stalls in Original, sync is lost at 8x and worse at 16x, and the GPS marker jumps back and forth. v0.7.0 played well there. The v0.9.1 AppImage is unusable at 8x and above, with "Video seek did not complete".
- **How sure:** reported by Marcus-P (Intel graphics, 7.2 GB memory, USB hard drive). Not reproduced here, and the cause is unknown. Bug 6 looks similar, and so did 3 to 5, which are fixed.
- **Idea for the marker (unproven):** `requestVideoFrameCallback` and `timeupdate` both write the playback time and can disagree. The log then says "Playback time went back".
- **Next:** release, then ask there for another try with "Copy playback details".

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
- **Replaying the last seconds after the trip has ended** sometimes starts again at 0:00. Once a video has ended, WebKitGTK loads it again in its own way, copies the whole clip (see `loadVideo` in `src/utils/videoLifecycle.ts`), and falls seconds behind with its own messages. If the video has ended before WebKitGTK reads that it is playing, it takes that for a new play. Jumping in from another clip, or from earlier in the same clip, is fine. Loading the clip again in the app would fix it, but its picture would go black.
- **Double-clicking the route** to zoom the map also jumps to that place in the video.
- **Clips kept on the card** are copied again by the next import, and ones deleted from the library come back.
- **A damaged GM recording** could end with a piece of another one if both have the same video settings. Never seen in a real clip.

## Fixed on `main`, not released yet

They affect v0.10.0 and earlier:

- After a jump, the cameras started one by one, and the app then moved the ones that were ahead or behind. On a slow computer such a move could take 10-15 s, and then needed another one. Now a jump starts all cameras together, and they wait for each other instead of being moved.
- On Linux, the player copied each whole clip to `/var/tmp` while it played, as fast as it could. After a jump, a camera then stopped for 0.2-0.4 s although it had all the video it needed, and the others waited for it. Now it only reads a few seconds ahead.
- On Linux, all cameras sometimes started again at 0:00 after a jump to the last seconds of a trip. With less than half a second left, it no longer starts to play and goes straight to the next clip, or stops.
- On Linux and macOS, if Front got stuck and restarting it never finished, nothing corrected playback any more until the user paused or jumped. Now that goes on after 5 s, and Front can be restarted again.
