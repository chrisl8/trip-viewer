# Roadmap

What we plan to work on next, in order. Nothing here is a promise or has a date. Feature ideas that aren't planned yet are in [DESIGN.md](DESIGN.md#future-ideas).

## Playback reliability

Trip Viewer plays up to four videos at once in the web engine that each system provides: WebView2 on Windows, WKWebView on macOS, WebKitGTK with GStreamer on Linux. Their versions and behavior differ, and so do the workarounds in our sync engine. The goal is smooth, synchronized playback on all of them, and a clear explanation when a computer can't keep up.

### 1. Better playback reports

**Done, in v0.10.0.** The "Copy playback details" button in Settings lets people show us what happened without a long test report. The app always keeps about the last 10 minutes in memory:

- Events: stalls, watchdog restarts, drift corrections, seeks, clip changes, and the playback time jumping backwards.
- About once a second: each camera's position and whether it is playing.
- The setup: app version, package type, web engine and GStreamer versions, GPU and video format.

It doesn't log every frame or write to disk, so it needs no debug mode. Nothing is sent anywhere: the user sees the text and decides whether to share it. It must not include file names, dates, places or GPS positions. It only records, and never changes playback.

### 2. Fix the playback problems our own tests found

`scripts/playback-test.py` shows these on an idle, fast computer, so we can work on them without waiting for reports from others:

- **Fixed:** after a jump, the other cameras played on without Front while it was still seeking.
- **Fixed:** after a jump far into a clip, a camera sometimes stopped for data, and the others waited for it for up to a second or so.

**Done when** both are fixed and the playback test passes every time. The rest is in [KNOWN_BUGS.md](KNOWN_BUGS.md), 6 and 8.

[Issue #30](https://github.com/chrisl8/trip-viewer/issues/30) reports Front stalls, lost sync and a jumping GPS marker in the v0.9.1 Flatpak on a Linux laptop where v0.7.0 played well. We don't know the cause, and these may be part of it. It stays open, but nothing here waits for it. When these are fixed, ask there for another try with "Copy playback details".

### 3. Review the playback code

Covers `SyncEngine.ts`, `useSyncEngine.ts`, `ChannelPanel.tsx` and the source switching and seeking in `PlayerShell.tsx`. It can go together with step 2. Questions to answer:

- Should `pauseIntentional` be split up? It stands for a user pause, a start in progress, a watchdog restart and shutdown.
- Should only one place write the playback time? Today both `requestVideoFrameCallback` and `timeupdate` do.
- Can one function work out where each camera should be? Several places do it now.
- Why does a camera sometimes stop for data just after a jump on Linux, and then stay up to 0.5 s behind? Corrections only start above that.
- Which parts of play, pause and seek should have a single owner? See [issue #45](https://github.com/chrisl8/trip-viewer/issues/45).
- Does `DESIGN.md` still describe how playback works?

**Done when** the findings are written down and the agreed ones are fixed in small changes with tests. This is not a rewrite.

### Tests that play video

`scripts/playback-test.py` plays a real Wolf Box trip on Linux and catches cameras that fall behind, wasted reads, and playback that doesn't recover on a slow drive. It needs private footage, so it only runs on the maintainer's computer. It fails now and then until step 2 is done. Still to do:

- Cover other cameras, then macOS and Windows on the maintainer's own computers. It won't run on GitHub, which has neither the footage nor real graphics cards.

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

Asked for in [issue #7](https://github.com/chrisl8/trip-viewer/issues/7). Clip export will be able to save all four GM Surround Vision cameras in one video, arranged like the surround view in the player: front above rear, with the mirrors turned beside them. It adds a layout to the existing export. The pull requests it waited for are merged. Promised to supett.

## People who are waiting for us

Everything here was asked for or offered by someone. Tell them in the issue when it's done. Bugs they reported are in [KNOWN_BUGS.md](KNOWN_BUGS.md).

- **Review the Wolf Box G930 support** from PartyLich ([pull request #47](https://github.com/chrisl8/trip-viewer/pull/47), [issue #48](https://github.com/chrisl8/trip-viewer/issues/48)). We said we'd review it soon.
  - Read the code before approving GitHub's test run, because it's their first pull request.
  - It changes how every camera's MP4s are read when there is old data after the end, and raises the GPS `CACHE_VERSION`. Check that other cameras still give the same results.
  - Nobody has tried the map or playback in the running app yet.
  - Left out on purpose: finding G930 cards in "Import from SD", and the more precise `.NMEA` files, which they have on another branch.
- **Newest trips first** in the trip list, as an option. Asked for by supett ([issue #7](https://github.com/chrisl8/trip-viewer/issues/7)).
- **Surround view export** for supett, see above.

## Waiting for someone else

- **Marcus-P** ([issue #30](https://github.com/chrisl8/trip-viewer/issues/30)): playback details from v0.10.2, and whether the folder window stays in front on GNOME. They also plan to build map following with a margin (F07). The playback design questions in [issue #45](https://github.com/chrisl8/trip-viewer/issues/45) come after that.
- **handras1** ([issue #11](https://github.com/chrisl8/trip-viewer/issues/11)): whether the 70mai A410 cleans up old previews on the card by itself.
- **Sample files** for cameras we can't support without them: Garmin Tandem from yotiko ([issue #9](https://github.com/chrisl8/trip-viewer/issues/9)), Rexing R4 from KillerOfPie ([issue #13](https://github.com/chrisl8/trip-viewer/issues/13)), and GPS for the Wolfcam X5 from megrog2 ([issue #14](https://github.com/chrisl8/trip-viewer/issues/14)).
