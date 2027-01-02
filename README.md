<img src="icon/icon-128.png" align="left" width="96" alt="Trip Viewer icon"/>

# Trip Viewer

**A free, open-source dashcam viewer with synchronized video and a live GPS map.**

<a href="#windows"><img src="icon/badges/windows.svg" alt="Windows" height="28"/></a> &nbsp; <a href="#macos"><img src="icon/badges/apple.svg" alt="macOS" height="28"/></a> &nbsp; <a href="#linux"><img src="icon/badges/linux.svg" alt="Linux" height="28"/></a>

<br clear="left"/>

Trip Viewer plays back footage from dashcams with one to four camera channels, keeping every channel perfectly in sync. A live OpenStreetMap view tracks your vehicle's GPS position as the video plays, with speed and heading shown on the map — a favorite feature among single-camera dashcam owners as well as multi-channel setups.

Hardware video decoding keeps playback smooth even at high resolution, and Trip Viewer runs as a lightweight native app on Windows, macOS, and Linux (~3 MB installer on Windows, signed DMG on macOS, Flatpak or AppImage on Linux).

**Built by [@chrisl8](https://github.com/chrisl8) and [contributors](#contributors):** [@Marcus-P](https://github.com/Marcus-P), [@snipeTR](https://github.com/snipeTR), [@Gbilato](https://github.com/Gbilato), [@gubiq](https://github.com/gubiq) and [@alinnastac](https://github.com/alinnastac), with [samples, testing and ideas](#samples-testing-and-ideas) from many others.

![Trip Viewer screenshot showing 3-channel synchronized playback with GPS map](screenshot.png)

https://github.com/user-attachments/assets/435002ee-15ad-41d4-a7eb-979f688c5d7b

## How to install

**Trip Viewer runs on Windows 10/11, macOS 11 (Big Sur) or later, and modern Linux distributions (tested on Ubuntu 22.04+).** No developer tools required.

### Windows

1. Go to the [Releases page](https://github.com/chrisl8/trip-viewer/releases)
2. Under the latest release, download the file ending in **`_x64-setup.exe`**
3. Run the installer — Windows may show a SmartScreen warning since the app is new and unsigned. Click **"More info"** then **"Run anyway"**
4. Launch **Trip Viewer** from your Start Menu

**One extra requirement on Windows:** Your dashcam probably records in HEVC (H.265) format. Windows needs a decoder for this. Trip Viewer will check on startup and link you to the Microsoft Store if it's missing. The [HEVC Video Extension](https://apps.microsoft.com/detail/9n4wgh0z6vhq) is a one-time install.

### macOS

1. Go to the [Releases page](https://github.com/chrisl8/trip-viewer/releases)
2. Check which chip your Mac has: **Apple menu → About This Mac**
   - **Apple M1 / M2 / M3 / M4** (or later) → download the file ending in **`_aarch64.dmg`**
   - **Intel** → download the file ending in **`_x64.dmg`**
3. Double-click the DMG to mount it, then drag **Trip Viewer** into the **Applications** folder
4. Launch **Trip Viewer** from Launchpad or Applications

The macOS build is code-signed and notarized by Apple, so you won't see Gatekeeper warnings on first launch. HEVC playback works out of the box — no codec extensions to install.

### Linux

There are two downloads on the [Releases page](https://github.com/chrisl8/trip-viewer/releases). Both include the video decoders they need.

**Flatpak (recommended): smoother playback**

1. [Set up Flatpak and Flathub](https://flathub.org/setup) if your distro doesn't have them already
2. Under the latest release, download the file ending in **`.flatpak`**
3. Install it: `flatpak install --user ./trip-viewer_*_x86_64.flatpak`
4. Launch **Trip Viewer** from your app menu

The first install also downloads the GNOME runtime, which is large. The Flatpak includes ffmpeg for timelapses. It can open footage in your home folder and on drives under `/mnt`, `/media` and `/run/media`. It tells you when a new version is out, and you install that the same way.

**AppImage: one file, updates itself**

1. Under the latest release, download the file ending in **`.AppImage`**
2. Make it executable: `chmod +x Trip.Viewer_*_amd64.AppImage`
3. Run it: `./Trip.Viewer_*_amd64.AppImage`

On newer distros the AppImage's playback may be choppy, at least with NVIDIA graphics cards, because it has to use an older WebKit than your system's.

Your tags and places are saved with your footage, so you can switch between the two. Just choose your library folder again.

If the window is blank, or playback is choppy or flickers, look under **Settings → Video display**. Can't see the window at all? Start Trip Viewer from a terminal with `--safe-video`.

## What it does

The app is organized as a top tab bar — **Player**, **Scan**, **Manage**, **Timelapse**, optional **Issues**, **Places**, and **Settings** — with a sidebar trip list and storage summary that's always visible.

- **Multi-channel synchronized playback (1–4 channels)** — every camera on your dashcam plays in lockstep. Click a side view to make it the main view. Double-click the main view for fullscreen, or press F to see every camera fullscreen.
- **Live GPS map** — an OpenStreetMap view tracks your vehicle position in real time as the video plays, with a trail showing where you've been. The map auto-pans to follow the vehicle but holds position during your own drag/zoom gestures so you can inspect a moment without being yanked back.
- **Speed and heading display** — real-time readouts overlaid on the map so you can see how fast you were going at any moment. Speed is in km/h or mph, based on your computer's region, or pick one under **Settings**.
- **Timeline with speed graph** — scrub through footage visually. The speed graph shows interesting moments (hard braking, acceleration) so you can jump right to them.
- **Timelapse pipeline** — _(requires ffmpeg installed on your system; the app prompts for the binary the first time you use the feature.)_ Pre-render fast-playback versions of every trip at 8× (constant), 16× (slows to 1× during events), and 60× (slows to 8× during events). Event detection uses GPS-derived hard braking, hard acceleration, and turning thresholds, plus the dashcam's own event flag. Pick the tier and channel mix from the **Timelapse** tab; the Library view shows per-trip status and lets you create or rebuild timelapses for a single trip. Once a trip has timelapses, you can delete the originals and keep playing the timelapse versions — see "Originals vs. timelapses" below. Encoding uses an NVIDIA, AMD or Intel graphics card automatically when it passes a short test (AMD and Intel on Windows and Linux only), and the CPU otherwise.
- **Export clip** — _(requires ffmpeg, set up from the **Timelapse** tab.)_ From a trip's `⋮` menu, render a stretch of the trip as one MP4 with all channels together: the main camera at 1920×1080 and the others small beside it (a side column that covers nothing, or picture-in-picture along the top or bottom edge). The four cameras of a GM Surround Vision Recorder can also be arranged like the surround view in the player. Choose which camera is the main one, which others to show, their size, the volume of each camera's sound, the quality, and H.264 (plays everywhere) or H.265 (smaller files, slower to encode). An optional GPS mini-map draws your route with a dot at the current position, either on a plain background (works offline) or over a street map: the street map downloads only the few OpenStreetMap tiles it needs, keeps them in a small cache for 7 days (as the tile usage policy asks) and credits OpenStreetMap contributors in the picture. A recording with no sound is exported without it. Channels recorded at different frame rates are brought to 30 fps. If the cameras' clocks are a little apart (the T800's cabin camera can run about a second ahead), a per-camera delay lines them up, and **Sync from sound** measures it for you from the audio.
- **SD card import** — pull footage directly off your dashcam's SD card. Files are copied with SHA-256 integrity verification — with an estimated time remaining during staging — then organized into your library. After a successful verified transfer, the imported clips and photos are deleted from the card, ready to go back in your dashcam. To keep them on the card, untick **Delete from card after import** when you start; the app remembers your choice. The card's folders, settings and other files stay, so the camera doesn't have to set the card up again. Tick **Only import events** to import just the clips your camera marked as events, plus the clips right before and after each one, from all its cameras. Everything else stays on the card, and the summary says how much. The option is off for every new import, and is only offered for cameras that mark events: 70mai, Wolf Box, Thinkware and GM. You can import the rest of a drive later, and the trip keeps its tags and timelapses. If some files can't be read, the rest are still imported, the summary lists the ones it skipped, and nothing is deleted from the card. Taking the card out of a Wolf Box while it records leaves a short last clip that won't play; an option in Settings, off by default, moves it to the trash after each import.
- **Import from a folder** — a non-destructive variant for files already on disk (e.g., manually copied off an SD card, or from a backup). Same trip detection and library organization, but nothing is wiped.
- **Trip detection** — automatically groups your footage into trips based on recording timestamps. No manual organization needed.
- **Trip operations** — delete a whole trip (originals, timelapses, tags), or merge trips manually if the auto-segmenter split one you wanted kept together. Tick several trips in the sidebar to act on them together; Shift-click selects a range. The list can start with the oldest or the newest trip, and the app remembers your choice.
- **Originals vs. timelapses** — timelapses are an archival format, not a cache. Deleting a trip's originals leaves its timelapses in place; the trip stays in the library and plays back from the timelapse tier. "Delete trip…" is the only action that removes everything.
- **Recording mode filter** — when the library contains several recording modes, the sidebar can filter trips by Normal, Event, Parking, or Time-lapse, showing only the modes present. The default is **All**. A trip containing several modes appears under each of them. Trips with only timelapses left appear just under All, and the sidebar says how many a filter leaves out.
- **Storage usage** — the sidebar shows total bytes used (originals + timelapses, plus any kept AVI files) and reclaimable bytes, with a one-click filter to surface the trips whose originals you can drop now that timelapses exist.
- **Auto-tagging scan pipeline** — a background scan analyses your library and tags segments as `event` (camera event flag from the dashcam), `stationary` (GPS shows the vehicle isn't moving), `silent` / `no_audio` (quiet or missing audio track), and any saved-place matches. Run it from the **Scan** tab; progress streams inline, and a per-trip × per-scan coverage matrix shows what each scan touched.
- **Places** — save a named location (lat/lon + radius) either manually or with one click from the player using the current segment's GPS. The next scan auto-tags any segment whose GPS track enters that place, turning "everything filmed at home" into a one-click filter. Trips whose originals you deleted are tagged too, from their saved route. Manage them from the **Places** tab.
- **Manage tab** — clean up your library from one table. Every trip shows its length, size, timelapse and scan status, and opens to list its segments. Filter by date, length, tag or missing scans, then tick whole trips or single segments to tag or delete them; Shift-click ticks a range, and the top checkbox ticks everything shown. Every change asks you to confirm first, and anything a filter hides is never touched.
- **Careful deletes** — one confirmation shows what goes and what stays. It warns about footage that was never scanned, and asks for an extra tick before deleting segments marked **Keep**, originals without complete timelapses, or your whole library. If a file can't be moved to the trash, it stays in the library so you can try again.
- **In-player selection mode** — open selection mode from the tag bar above the timeline, then click — or shift-click for a range — to select segments directly on the timeline. A single bulk-delete action trashes every channel file for the whole selection. A one-segment delete button is right there too for quick cleanup as you watch.
- **Issues view** — a classified triage list for any file the scanner couldn't ingest. Each row is tagged by reason (invalid filename, unreadable, missing `moov`, corrupt box structure, no video track, other) with per-row reveal-in-folder, copy-path, and move-to-trash actions, plus a filter-gated bulk delete. The tab only appears when there's something to triage. Clips a Wolf Box was interrupted in, by pulling the card or losing power, get a **Repair** button that makes them playable again with sound and GPS, up to the moment they were cut off.
- **Deletes go to the OS recycle bin** — everything the app deletes (segments, issue files, places) goes to your system trash, so nothing is permanently gone until you empty it yourself.
- **Window state is remembered** — the app restores its last size, position, and maximized state across launches.
- **Keyboard shortcuts** — Space to play/pause, arrow keys to seek, brackets to change speed. Click "Keyboard shortcuts" in the sidebar footer for the full list.
- **Auto-updates** — the app checks for new versions on startup and offers a one-click update.

## Supported dashcams

Trip Viewer auto-detects common dashcam filename formats at import time. You just point it at a folder of video files — no renaming, no manual configuration.

Currently recognized formats:

- **Wolf Box** (3-channel: front / interior / rear) — filenames like `2026_03_15_173951_02_F.MP4`. Full GPS support via the ShenShu metadata parser.
- **Wolf Box G930** (2-channel: front / rear) — filenames like `CH1-20261226-194319.mp4`, where `CH1` is the front and `CH2` the rear camera. Names ending in `[G]` are marked as events. GPS position, speed and heading are read from the video itself. Open the card using folder import; SD-card auto-detection is not included.
- **Thinkware** (2-channel: front / rear) — filenames like `REC_2026_03_06_07_25_52_F.MP4` or `EVT_...` for event recordings. The U3000 Pro's shorter `REC_20261003_102442_F.MP4` names are recognized too. SD cards with Thinkware folder structure (`cont_rec/`, `evt_rec/`, etc.) are auto-detected at import. **U3000 Pro** GPS (position, speed, heading) is decoded once per second and was checked against the on-screen speed of a real clip. The other tested Thinkware model does not record GPS; for clips without it, the map panel is hidden and replaced with a compact caption.
- **Miltona MNCD60** (single-channel) — filenames like `FILE211202-151504-000406F.MOV`. GPS support via the proprietary `gps0` atom (NovaTek-family chipset), with speed readout from the embedded km/h byte. GPS coordinates were ground-truthed against seven on-screen overlay readings from a reference clip.
- **70mai 4K T800** (3-channel: front / rear / cabin) — filenames like `NO20261018-221543-000352F.MP4`, where the last letter is `F` (front), `R` (rear) or `C` (cabin). The camera saves each channel in its own folder (`Front/`, `Rear/`, `Cabin/`); Trip Viewer groups them by timestamp and counter, so just point it at the parent folder (e.g. `Normal/`). The **A410** uses the same names but ends rear files with `B` instead of `R`; both are recognized. T800 GPS (position, speed, heading) is decoded from the per-frame telemetry track, 1 Hz, and was checked against the on-screen overlay of a real clip. Only northern/eastern-hemisphere footage has been tested; southern/western positions are assumed to be stored as negative values. Event-clip naming (`EV…`) is assumed, not yet confirmed — samples welcome. The **A410** keeps its GPS in hidden `GPSData…txt` files on the card instead of in the clips. Import the whole card, and Trip Viewer saves that log in your library's `GPS` folder and matches it to your clips. The **A810** (with the optional **RC12** rear camera, `B`) writes the same log with the clip's `.MP4` extension included, which is recognized too. The camera overwrites old entries, so import regularly; clips you imported earlier get their route too, as long as the log still covers them. The A410 also keeps a small preview of each front clip in a hidden folder (`Normal/.s_Front`); imports leave those on the card. The SD-card import finds 70mai cards too, and has been used with a real A410 card; the folder import works as well, and never deletes anything.
- **VIOFO A229 Pro 3CH** — front/interior/rear files such as `2026_0831_065229_000646F.MP4`, counter-free `2025_0706_201953_F.MP4`, and parking `2023_0821_180010_062PF.MP4`. Channels are grouped by timestamp and parking marker, since counters can differ between channels. Novatek GPS position, speed and heading are decoded with bounds checks, source-order timestamp validation, duration constraints, field-level outlier checks and UTC-supported validation across adjacent clips. Map lines stop at missing fixes, time discontinuities and dateline crossings. These safeguards reduce false cross-continent tracks without restricting valid footage to a particular region; ambiguous or unsupported telemetry cannot always be resolved. Hands-on fork testing covers A229 Pro 3CH on Ubuntu 24.04 LTS and Windows 11. An A129 Duo owner has also tested an earlier version of this support (see #21). Open the card using folder import; VIOFO SD-card auto-detection is not included. Protected VIOFO clips in `RO` are marked as events, and import preserves that directory context. Parking alone does not mark a clip as an event. Different recording modes stay in separate segments, and parking clips get their own trip, separate from the drive before or after. Already flattened files cannot recover a lost `RO` flag from their filenames alone.
- **Wolfcam X5** (front / interior / rear) — filenames like `20260830154425_000001F.MP4`, with each camera in its own folder. Open the card using folder import. Recognized by filename only so far: untested with real clips, and GPS is not decoded yet.
- **GM Surround Vision Recorder** (4-channel: front / rear / left mirror / right mirror) — filenames like `19068_20261230T102353_FR_NRML_NP.avi`, where `FR`, `RR`, `ML` or `MR` is the camera. **Import from SD** recognizes the card. The camera records AVI files, which the app can't play, so the import makes an MP4 of each one without re-encoding, checks that every frame is identical, and keeps your AVI unchanged in the library's `AVI originals` folder. If a recording was cut short, for example because the camera lost power, the MP4 holds what could be saved and the import summary names the file. You can remove the AVIs later from the **Manage** tab, which keeps any AVI that holds more than its MP4. If v0.9.1 made some videos too short, the same tab offers to make them again. **Surround view** shows front above rear with the mirrors turned beside them, so forward is up; click a camera to enlarge it. Clips the camera protected (`_PR`) are marked as events. Clips recorded before the camera's clock was set (`19800000T000000`) show up in January 1980 or later that year, in the order they were recorded. Recordings have no GPS. Tested with real clips from one vehicle.
- **Generic 4-channel** (best-effort) — filenames like `2026_03_06_072552_A.MP4` through `..._D.MP4` (or `_1` through `_4`). Labeled "Channel A" through "Channel D". GPS not yet implemented for this format.

If your dashcam uses a different naming convention, [open an issue](https://github.com/chrisl8/trip-viewer/issues) with a few example filenames (and ideally a sample file) and I'll add support. The parser architecture is modular and new format support is a small, low-risk addition.

## Contributors

Trip Viewer is better because of the people who have given their time and code to it. Thank you!

- **[@Marcus-P](https://github.com/Marcus-P)** — VIOFO camera support, clicking the route to jump there, smoother jumps between clips, faster library scans, zooming in on paused video, more reliable playback, safer saved GPS routes, clearer event clips, and making timelapses on NVIDIA, AMD and Intel graphics cards only after checking that they work
- **[@snipeTR](https://github.com/snipeTR)** — importing only event clips, filtering trips by recording mode, GPS for the 70mai A810, and refusing imports that could damage a library on the card
- **[@Gbilato](https://github.com/Gbilato)** — exporting a clip as one video with all its cameras, and 70mai T800 support, including GPS
- **[@gubiq](https://github.com/gubiq)** — smoother video in the Linux AppImage, by using the computer's own video drivers
- **[@alinnastac](https://github.com/alinnastac)** — the first version of VIOFO support, and testing it with an A129 Duo

GitHub has [the full list of code contributions](https://github.com/chrisl8/trip-viewer/graphs/contributors). If you'd like to join in, see [Development](#development).

### Samples, testing and ideas

Camera support depends on people sharing their clips, testing and explaining what went wrong:

- **[@handras1](https://github.com/handras1)** — clips, GPS logs and repeated testing for the 70mai A410, plus ideas like full screen for all cameras and clicking the map
- **[@kredden](https://github.com/kredden)** — asked for two-camera and Thinkware F200 Pro support, explained how that camera stores files, and tested the early Windows and Mac versions
- **[@Adam368aol](https://github.com/Adam368aol)** — clips and testing for the Thinkware U3000 Pro and its GPS
- **[@Volkor3-16](https://github.com/Volkor3-16)** — the first 70mai T800 sample and file details
- **[@megrog2](https://github.com/megrog2)** — file details for the Wolfcam X5
- **[@alex-noname](https://github.com/alex-noname)** — file details and early testing for the VIOFO A229 Pro
- **[@supett](https://github.com/supett)** — untouched clips from the GM Surround Vision Recorder, details on how it stores them, damaged recordings to test with, and the idea for the surround view
- **[@KillerOfPie](https://github.com/KillerOfPie)** and **[@yotiko](https://github.com/yotiko)** — details, and some samples, for cameras we hope to support: the Rexing R4 and Garmin Tandem

## Built with AI

This project was built with significant help from [Claude Code](https://claude.ai/claude-code) (Anthropic's AI coding assistant). I'm a full-time software developer, and Claude Code was an excellent collaborator — it helped with architecture decisions, wrote the Rust backend and React frontend, reverse-engineered the dashcam GPS format, and built the entire SD card import pipeline. The result is a codebase I understand fully and maintain myself, with AI as a force multiplier. Other people have written important parts of it too: see [Contributors](#contributors).

If you're curious about how it was built, the [DESIGN.md](DESIGN.md) document covers the architecture decisions and tech stack in detail.

## Feature requests and bug reports

I actively maintain this project and I'm interested in making it better. If you:

- **Found a bug** — [open an issue](https://github.com/chrisl8/trip-viewer/issues) with what happened and what you expected. If videos stutter, freeze or drift apart, use **Settings → Copy playback details** soon after it happens and paste the result into the issue. It contains no file names, dates, places or GPS positions
- **Want a feature** — [open an issue](https://github.com/chrisl8/trip-viewer/issues) describing what you'd like. Some ideas I'm already thinking about: audio source selection, GPX track export, camera view flipping, and AI-powered footage search
- **Have a different dashcam** — I'd love to add support for it. Open an issue with your dashcam model and, if possible, a sample file

### Known bugs and plans

[KNOWN_BUGS.md](KNOWN_BUGS.md) lists the bugs we know about, in the order we plan to fix them, and [ROADMAP.md](ROADMAP.md) has the bigger plans. Both are written as working notes, so they get technical. If your bug isn't listed, or you can add something about one that is, please [open an issue](https://github.com/chrisl8/trip-viewer/issues).

### If an update breaks things

If a new release breaks something for you, uninstall it via your OS and reinstall the previous version from the [Releases page](https://github.com/chrisl8/trip-viewer/releases). Please also file a bug report. Auto-update prompts can be dismissed if you want to stay on a working version.

## Development

If you want to build Trip Viewer from source or contribute:

### Prerequisites

- Node.js 20+
- Rust 1.70+ (via [rustup](https://rustup.rs/))
- **Windows:** HEVC Video Extension (see [Windows install](#windows) above)
- **macOS:** Xcode Command Line Tools (`xcode-select --install`). HEVC playback works natively via AVFoundation — no extra codecs needed. Local `npm run tauri build` produces a DMG for the host architecture only; `scripts/mac-release.sh` builds the released Intel and Apple Silicon versions.
- **Linux:** `webkit2gtk-4.1`, `gstreamer1.0-libav`, `gstreamer1.0-plugins-bad`, plus Tauri's standard build deps (see [Tauri prerequisites](https://tauri.app/start/prerequisites/)). For full distro-specific setup — including the distrobox path for atomic distros like Bazzite/Silverblue — see [LINUX_DEV_SETUP.md](LINUX_DEV_SETUP.md).
- **Optional — ffmpeg** for the timelapse feature. Included in the Flatpak, but not in the other downloads, and not required for playback or import; install from your platform's usual source (Windows: [gyan.dev builds](https://www.gyan.dev/ffmpeg/builds/) or `winget install ffmpeg`; macOS: `brew install ffmpeg`; Linux: distro package). The app prompts for the binary path the first time you open the Timelapse tab and validates it before use.

### Build and run

```bash
npm install
npm run tauri dev      # Development mode (hot-reload)
npm run tauri build    # Production build (creates installer)
```

First build compiles the Rust backend (~2 minutes). Subsequent builds use incremental compilation (~10 seconds).

### Tech stack

| Layer              | Technology                                                                                 |
| ------------------ | ------------------------------------------------------------------------------------------ |
| App framework      | Tauri v2 (Rust backend, WebView2 on Windows / WKWebView on macOS / WebKitGTK 4.1 on Linux) |
| Frontend           | React 19, TypeScript, Tailwind CSS v4, Zustand                                             |
| Maps               | Leaflet + react-leaflet + OpenStreetMap                                                    |
| Video sync         | `requestVideoFrameCallback` API                                                            |
| Container parsing  | `mp4` crate (pure Rust, no ffprobe)                                                        |
| GPS decoding       | Custom ShenShu MetaData (Wolf Box), G930 metadata-track, NovaTek gps0 atom (Miltona), 70mai telemetry-track, Thinkware NMEA text-track, and VIOFO Novatek GPS descriptor parsers |
| Audio analysis     | `symphonia` (pure Rust decoder, AAC / MP3 / ISO-MP4) for silence detection                 |
| File hashing       | SHA-256 via `sha2` crate                                                                   |
| Tag + Place store  | SQLite via `rusqlite` (bundled) + `rusqlite_migration`                                     |
| File deletion      | `trash` crate — OS recycle bin (recoverable)                                               |
| Timelapse encoding | ffmpeg (user-supplied, not bundled), on NVIDIA, AMD or Intel graphics when available                 |
| Parallelism        | `rayon` (metadata probing, scan workers, parallel timelapse rebuild)                       |
| CI/CD              | GitHub Actions for NSIS (Windows), Flatpak and AppImage (Linux) + DMG built on a Mac (Intel and Apple Silicon) + auto-updater |

See [DESIGN.md](DESIGN.md) for architecture decisions and [RELEASING.md](RELEASING.md) for release instructions.

## Support

Trip Viewer is free and always will be. If it's been useful to you and you'd like to say thanks, there are two low-key ways:

- ⭐ **[Star the repo](https://github.com/chrisl8/trip-viewer)** — it's a signal that people are actually using it, which keeps me motivated to keep going.
- ☕ **[Buy me a coffee](https://buymeacoffee.com/chrisl8)** — if you'd like to chip in toward development, this is the place.

Either one is appreciated. Neither is expected.

## License

[MIT](LICENSE)
