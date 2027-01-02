# Known bugs

Every bug we know of that isn't fixed, in the order to fix them. Last checked against the code on 2026-12-31 (`4d5f3cf`). Features and bigger playback work are in [ROADMAP.md](ROADMAP.md).

When you fix one, delete its entry and say so in the commit. Add new ones here, not in a separate list. Don't renumber: other notes may point to the numbers. Numbers 2 to 7, 11, 13, 14, 21 to 24, 26 and 27 are fixed.

**How sure we are** is part of each entry: *reproduced* means it was seen here, *from the code* means nobody has triggered it yet, *reported* means only a user has seen it.

## First: lost data

### 1. A timelapse can show a clip at the wrong time after the clip was in another trip
- **What happens:** if a clip that a timelapse shows ends up in another trip and later comes back, video and timeline of that timelapse may not match. Nothing is lost. This is what is left of a bug that could also drop the only copy of deleted footage.
- **How sure:** reproduced with random histories in `src-tauri/src/db/rescan_tests.rs`, which skips this check (`adrift`). Not seen in the app.
- **Where:** `realign` in `src-tauri/src/db/trip_changes.rs` only knows which clips were in the trip before and after a scan, not which ones a timelapse shows.
- **Can't be fixed:** if v0.10.2 or older forgot the clips of a trip, the same can happen when some of them are imported again.

## Second: playback

Before each try, check that nothing is compiling (`pgrep rustc`), and repeat it at least 5 times. Seen on Linux with an RTX 3080 Ti, WebKitGTK 2.54.6 and GStreamer 1.28.10. Trip seconds are for the first trip of the `short-merge` footage.

### 8. Front falls behind for a moment after a jump on a Linux laptop (issue #30, F12)
- **What happens:** after some jumps and switches, Front gets 0.3-0.7 s behind the other cameras. They wait for it, and all are together again within a second or two.
- **How sure:** reported by Marcus-P with playback details from the v0.10.3 Flatpak (Intel graphics, 7.2 GB memory with 4.6 GB of swap in use, USB hard drive, H.264 from a VIOFO). Two minutes of Original stayed in sync, and 17 switches between timelapses needed no Pause and Play. Up to v0.10.0, cameras stood still there until Pause and Play. Not reproduced here, and why Front is slow is unknown.
- **The GPS marker** jumped back and forth at 8x in v0.9.1, and behaved well in v0.10.0 and v0.10.3. But the v0.10.3 details say "Playback time went back" twice, by 0.54 and 0.41 s, one or two seconds after Play in Original. `requestVideoFrameCallback` and `timeupdate` both write the playback time and can disagree.
- **Next:** the single writer for the playback time in step 3 of the roadmap.

### 9. Black picture with colored noise between clips and speeds (issue #30, F11)
- **What happens:** between two clips, all cameras are black for a moment. Now and then there are horizontal bands of colored noise, also when switching speed, mostly to 60x and back to 16x.
- **How sure:** reported by Marcus-P, with a screenshot from the v0.10.0 Flatpak, and again in v0.10.3. Here the black part is gone, and we never saw the noise.
- **Clue:** in the screenshot, the noise starts exactly at the top edge of the picture in all three cameras, not at the top of the panel. So it is probably a picture whose memory was only partly filled: either the video, or the canvas that holds the old picture (`ChannelPanel.tsx`).
- **Next:** Marcus-P was asked to try Settings > Video frames > "Direct" ("Copy" was in use), and for a phone video. If "Direct" has no noise, look at how the web engine copies frames.

### 10. The whole page froze (seen once)
- **What happens:** no answer for 120 s after the first jump of a fresh start, in the "no GPU decoding" run on 2026-12-31. The cause is unknown.
- **How sure:** seen once, and not again in 90 jumps, 20 fresh starts and 2 complete test sets.
- **Next:** nothing until it comes back. `scripts/real_app.py` then prints `THE APP FROZE` and a command that shows what every thread was doing.

## Third: wrong results for some cameras

### 12. A camera can lag in a timelapse after it dropped video
- **What happens:** in one real trip, Front lost 4 s and Rear 8 s of video while the sound went on. Those cameras then lag up to about 1 s of playback at 8x for the rest of the timelapse.
- **How sure:** reproduced in one trip. Four others have similar small jumps and weren't checked.
- **Where:** the plan uses each clip's video length, but ffmpeg joins clips by their longest track. Likely fix: use the same length in both. Existing timelapses would have to be made again.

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

### 25. Jumping to another clip while the next one loads stops playback
- **What happens:** when one clip has just ended and the next is still loading, a click on the timeline in a third clip loads that clip, but doesn't play it. Clicking Play helps.
- **How sure:** seen once, with four copies of the app running at the same time. The playback details show both clips loading and no "Play" after that. Older than v0.10.2.
- **Where:** probably `shouldAutoPlay` in `PlayerShell.tsx`.

## Waiting for more information

- **Slow start (issue #30, F06):** Marcus-P waited about 10 to 15 s for the v0.10.3 Flatpak, and under 2 s for v0.10.0. They were asked for the output of two timed starts, one after a reboot. The app itself doesn't log how long its start takes; add that to the playback details if the output isn't enough.
- **Silent playback at the start (issue #30, F01):** reported once, on a source build of v0.8.0. The volume was at zero and raising it helped. It didn't come back.

## Known limits we don't plan to fix

- **Choppy AppImage on newer Linux systems:** it carries an older WebKitGTK. Recommend the Flatpak. See [LINUX_DEV_SETUP.md](LINUX_DEV_SETUP.md).
- **If the front camera's file won't load,** the other cameras show a picture but can't play, because Front sets the timing.
- **Replaying the last seconds after the trip has ended** sometimes starts again at 0:00. Once a video has ended, WebKitGTK loads it again in its own way, copies the whole clip (see `loadVideo` in `src/utils/videoLifecycle.ts`), and falls seconds behind with its own messages. If the video has ended before WebKitGTK reads that it is playing, it takes that for a new play. Jumping in from another clip, or from earlier in the same clip, is fine. Loading the clip again in the app would fix it, but its picture would go black.
- **Double-clicking the route** to zoom the map also jumps to that place in the video.
- **Clips kept on the card** are copied again by the next import, and ones deleted from the library come back.
- **A damaged GM recording** could end with a piece of another one if both have the same video settings. Never seen in a real clip.

## Fixed on `main`, not released yet

They affect v0.10.3 and earlier:

- An export of several recordings could leave out the whole first one without a warning, and then show the others too early. It happened with ffmpeg before 9.1, such as the one in the Flatpak, if the recordings have no sound and the clip started before the first one's second keyframe. Mostly recordings with B-frames were affected, such as ones made or converted with ffmpeg. Timelapses weren't. Found here, not reported.
