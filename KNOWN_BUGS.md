# Known bugs

Every bug we know of that isn't fixed, in the order to fix them. Last checked against the code on 2026-12-31 (`4d5f3cf`). Features and bigger playback work are in [ROADMAP.md](ROADMAP.md).

When you fix one, delete its entry and say so in the commit. Add new ones here, not in a separate list. Don't renumber: other notes may point to the numbers. Numbers 2 to 5, 7, 11, 13, 14, 21 to 24 and 26 are fixed.

**How sure we are** is part of each entry: *reproduced* means it was seen here, *from the code* means nobody has triggered it yet, *reported* means only a user has seen it.

## First: lost data

### 1. A timelapse can show a clip at the wrong time after the clip was in another trip
- **What happens:** if a clip that a timelapse shows ends up in another trip and later comes back, video and timeline of that timelapse may not match. Nothing is lost. This is what is left of a bug that could also drop the only copy of deleted footage.
- **How sure:** reproduced with random histories in `src-tauri/src/db/rescan_tests.rs`, which skips this check (`adrift`). Not seen in the app.
- **Where:** `realign` in `src-tauri/src/db/trip_changes.rs` only knows which clips were in the trip before and after a scan, not which ones a timelapse shows.
- **Can't be fixed:** if v0.10.2 or older forgot the clips of a trip, the same can happen when some of them are imported again.

## Second: playback

Work on 6 and 8 together, because they probably affect each other. This is step 2 of the roadmap. Before each try, check that nothing is compiling (`pgrep rustc`), and repeat it at least 5 times. Seen on Linux with an RTX 3080 Ti, WebKitGTK 2.54.6 and GStreamer 1.28.10. Trip seconds are for the first trip of the `short-merge` footage.

### 6. After switching to 8x on a slow drive, Front stalls
- **What happens:** Front stood still for about 1.5 s, and it took 4-7 s to recover.
- **How sure:** probably fixed by the two changes to jumps in v0.10.1 (`1958bf1`, `0261301`), but not proven. It was reproduced in 2 of 2 early runs of `python3 scripts/playback-test.py --only "slow disk"`, step "switch to 8x". On 2027-01-01, no camera stalled in 18 switches on that slow disk. With `ed46fd8`, from before those changes, Rear stalled for up to 1.5 s in 2 of 11, and Front never did.
- **Also:** Marcus-P saw Front stall after a switch to 8x in the v0.10.0 Flatpak, which doesn't have those changes. There, recovery was off while Front started, which v0.10.1 fixes too.
- **Next:** delete this if issue #30 doesn't show it in v0.10.1 or later.

### 8. Cameras stall and lose sync on a Linux laptop (issue #30, F12)
- **What happens:** in the v0.10.0 Flatpak, Front or Rear sometimes stands still after a start or a switch between Original, 8x, 16x and 60x. Pause and Play helps. Later runs, and jumps at 8x, were fine. In v0.9.1 it was worse, and v0.7.0 played well there. The v0.9.1 AppImage was unusable at 8x and above, with "Video seek did not complete".
- **How sure:** reported by Marcus-P with playback details (Intel graphics, 7.2 GB memory with 5.4 GB of swap in use, USB hard drive, H.264 from a VIOFO). Not reproduced here. They didn't recover because recovery was off while Front started, which v0.10.1 fixes. Why they stalled is unknown.
- **Also there:** Rear played 0.4 s behind for 18 s in Original. The app only corrects a camera that is more than 0.5 s behind (`REANCHOR_DRIFT_S`).
- **The GPS marker** jumped back and forth at 8x in v0.9.1, but not in v0.10.0. If it comes back: `requestVideoFrameCallback` and `timeupdate` both write the playback time and can disagree. The log then says "Playback time went back".
- **Next:** look at the playback details from v0.10.1 or later that we asked for there.

### 9. Black picture with colored noise between clips (issue #30, F11)
- **What happens:** between two clips, all cameras are black for a moment, with horizontal bands of colored noise.
- **How sure:** reported by Marcus-P, with a screenshot from the v0.10.0 Flatpak. In v0.9.1 it was half a second of black or frozen picture, and 0.7-1.2 s before that. Here the black part is gone, and we never saw the noise.
- **Idea (unproven):** the noise could be graphics memory that is shown before a picture was drawn into it. The canvas with the old picture (`ChannelPanel.tsx`) should cover the video then.

### 10. The whole page froze (seen once)
- **What happens:** no answer for 120 s after the first jump of a fresh start, in the "no GPU decoding" run on 2026-12-31. The cause is unknown.
- **How sure:** seen once, and not again in 90 jumps, 20 fresh starts and 2 complete test sets.
- **Next:** nothing until it comes back. `scripts/real_app.py` then prints `THE APP FROZE` and a command that shows what every thread was doing.

## Third: wrong results for some cameras

### 12. A camera can lag in a timelapse after it dropped video
- **What happens:** in one real trip, Front lost 4 s and Rear 8 s of video while the sound went on. Those cameras then lag up to about 1 s of playback at 8x for the rest of the timelapse.
- **How sure:** reproduced in one trip. Four others have similar small jumps and weren't checked.
- **Where:** the plan uses each clip's video length, but ffmpeg joins clips by their longest track. Likely fix: use the same length in both. Existing timelapses would have to be made again.

### 27. An export of several recordings can leave out the first one
- **What happens:** if the recordings have B-frames (pictures stored out of order), the export starts with the second recording. With a keyframe every second, only up to a second is missing. Nothing warns about it.
- **How sure:** reproduced with ffmpeg alone, versions 8.0.1 and 8.1.4. The second one is in our Flatpak. Version 9.1 is fine. Only clips made or converted with ffmpeg are affected: none of the camera originals we have use B-frames.
- **Where:** `build_args` in `src-tauri/src/export/layout.rs` seeks with `-ss` in a list of files. Without `-ss`, the same list is read correctly. To try it: two clips from `libx264` with its default settings, in a concat list, read with `-ss 0`.
- **Not checked:** timelapses, which also join recordings.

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

- **Silent playback at the start (issue #30, F01):** reported once, on a source build of v0.8.0. The volume was at zero and raising it helped. It didn't come back.

## Known limits we don't plan to fix

- **Choppy AppImage on newer Linux systems:** it carries an older WebKitGTK. Recommend the Flatpak. See [LINUX_DEV_SETUP.md](LINUX_DEV_SETUP.md).
- **If the front camera's file won't load,** the other cameras show a picture but can't play, because Front sets the timing.
- **Replaying the last seconds after the trip has ended** sometimes starts again at 0:00. Once a video has ended, WebKitGTK loads it again in its own way, copies the whole clip (see `loadVideo` in `src/utils/videoLifecycle.ts`), and falls seconds behind with its own messages. If the video has ended before WebKitGTK reads that it is playing, it takes that for a new play. Jumping in from another clip, or from earlier in the same clip, is fine. Loading the clip again in the app would fix it, but its picture would go black.
- **Double-clicking the route** to zoom the map also jumps to that place in the video.
- **Clips kept on the card** are copied again by the next import, and ones deleted from the library come back.
- **A damaged GM recording** could end with a piece of another one if both have the same video settings. Never seen in a real clip.

## Fixed on `main`, not released yet

They affect v0.10.2 and earlier:

- In an exported clip, a camera whose recording ended early kept showing its last picture. Cameras could also be out of step if the clip started after that end, or if the front recording was the short one. The missing part is now empty, and a message says so.
- "Make videos again" didn't say which AVI files failed, or why (issue #7). Now the dialog lists them with the reason, and `.logs/dashcam-<date>-videos.log` has every file. If no video is too short but some AVIs have none, Manage now offers "Make missing videos…". Tell supett when it's released.
- Front and rear files of a VIOFO whose names are 4 or 5 seconds apart showed as two clips (reported by alinnastac in PR #21, for an A129 Duo). Now they are one. In a library that already has them as two, tags and timelapses move to the joined clip. Tell alinnastac when it's released.
- If all originals of a trip were deleted and other clips joined it later, "Discard all" in a merge or "Rebuild all" could drop timelapses that were the only copy. The library now remembers that those clips are gone, also in libraries from older versions. A clip deleted outside the app keeps its place in the timeline if its trip has a timelapse. Found here, not reported.
- Previews from a 70mai A410 that v0.8.0 and earlier imported stayed in the library, even after their trip was deleted (issue #11). Now they go with their video, and Manage offers "Remove previews…". A preview without a readable full video stays. Tell handras1 when it's released: we had told them to delete the files by hand.
