# Roadmap

What we plan to work on next, in order. Nothing here is a promise or has a date. Feature ideas that aren't planned yet are in [DESIGN.md](DESIGN.md#future-ideas).

## Playback reliability

Trip Viewer plays up to four videos at once in the web engine that each system provides: WebView2 on Windows, WKWebView on macOS, WebKitGTK with GStreamer on Linux. Their versions and behavior differ, and so do the workarounds in our sync engine. The goal is smooth, synchronized playback on all of them, and a clear explanation when a computer can't keep up.

### 1. Better playback reports

**Built, in the next release.** The "Copy playback details" button in Settings lets people show us what happened without a long test report. The app always keeps about the last 10 minutes in memory:

- Events: stalls, watchdog restarts, drift corrections, seeks, clip changes, and the playback time jumping backwards.
- About once a second: each camera's position and whether it is playing.
- The setup: app version, package type, web engine and GStreamer versions, GPU and video format.

It doesn't log every frame or write to disk, so it needs no debug mode. Nothing is sent anywhere: the user sees the text and decides whether to share it. It must not include file names, dates, places or GPS positions. It only records, so it can ship before step 2 is done.

### 2. Find the cause of the v0.9.1 playback report

[Issue #30](https://github.com/chrisl8/trip-viewer/issues/30) reports Front stalls, lost sync and a jumping GPS marker in the v0.9.1 Flatpak on a Linux laptop where v0.7.0 played well.

- Repeat v0.7.0 against v0.9.1 on that laptop, with the same trip. If v0.7.0 is still better, test one or two releases in between.
- Compare v0.7.0 and v0.9.1 on our own machine, with limited CPU and memory.

**Done when** we know which release introduced it, or that it isn't tied to a release.

### 3. Review the playback code

Covers `SyncEngine.ts`, `useSyncEngine.ts`, `ChannelPanel.tsx` and the source switching and seeking in `PlayerShell.tsx`. The review can start during step 2, but changes wait until step 2 is done, so they don't hide the cause. Questions to answer:

- Should `pauseIntentional` be split up? It stands for a user pause, a start in progress, a watchdog restart and shutdown.
- Should only one place write the playback time? Today both `requestVideoFrameCallback` and `timeupdate` do.
- Can one function work out where each camera should be? Several places do it now.
- Should drift correction leave the other cameras alone while the master is stalled?
- Why does a camera sometimes stop for data just after a jump on Linux, and then stay up to 0.5 s behind? Corrections only start above that.
- Which parts of play, pause and seek should have a single owner? See [issue #45](https://github.com/chrisl8/trip-viewer/issues/45).
- Does `DESIGN.md` still describe how playback works?

**Done when** the findings are written down and the agreed ones are fixed in small changes with tests. This is not a rewrite.

### Tests that play video

`scripts/playback-test.py` plays a real Wolf Box trip on Linux and catches cameras that fall behind, wasted reads, and playback that doesn't recover on a slow drive. It needs private footage, so it only runs on the maintainer's computer. Still to do:

- Look into why a jump within a clip that is still being read can hang with a slow CPU (`--only "slow CPU"`), and then make that run part of the normal set.
- Cover other cameras, then macOS and Windows on the maintainer's own computers. It won't run on GitHub, which has neither the footage nor real graphics cards.
- Look into why the other cameras play on without Front while it is still seeking, for 5-6 seconds. It was seen on the slow drive, and at full speed on an idle computer, so the normal test fails now and then.
- Look into why a camera sometimes stops for data after a jump far into a clip and falls 1-2 seconds behind until the app moves it back, even at full speed on an idle computer.

### 4. Clear advice for Linux

Recommend the Flatpak first, because it is the one Linux package where we choose the runtime. Describe the AppImage as the fallback, and say what its limits are.

### 5. Playback engine spike

An experiment, not a decision to switch. It asks whether the web engines are the problem, and if so, whether another engine is better. Stop at the first stage that settles it:

1. **Test page.** Several synchronized videos with counters for drift and dropped frames, without the rest of the app. Run it in WebKitGTK with original clips and 8x timelapses, on a computer that has the problem. If it plays well there, the fault is probably in our code, and we fix that instead.
2. **Small prototypes**, if the web engine is at fault:
   - **Electron:** the same browser engine everywhere, and the test page runs in it as it is. The main risk is HEVC, which Wolf Box cameras record: Chromium may depend on the graphics hardware to decode it, and that is least dependable on Linux. It also means a much larger download.
   - **mpv:** the same player and decoders everywhere, and HEVC can be decoded in software. The main risk is showing native video inside our window. The prototype must show three synchronized cameras in a Tauri window with one of our overlays on top, on Windows and Wayland first.
3. **Other computers.** Run what works on Windows, macOS and a Linux laptop with integrated graphics.
4. **Estimate the port.** The import code stays in Rust either way.

**Go on only if** HEVC plays on every platform we support, and playback is clearly better than in the current app on the same computer and footage. If it's about the same, we stay with what we have.

mpv comes before the other native options because it is a complete player made for embedding. WebKitGTK already uses GStreamer on Linux, and shipping it on Windows and macOS is more work. Precise sync between cameras is likely harder with LibVLC. FFmpeg only decodes, so we would have to write the player. `DESIGN.md` rejects an experimental Tauri plugin for mpv, not mpv itself.

## Surround view export

Asked for in [issue #7](https://github.com/chrisl8/trip-viewer/issues/7). Clip export will be able to save all four GM Surround Vision cameras in one video, arranged like the surround view in the player: front above rear, with the mirrors turned beside them. It adds a layout to the existing export, and comes after the encoding and sidebar pull requests that are waiting for review.
