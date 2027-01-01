# Releasing Trip Viewer

Pushing a version tag (e.g. `v0.2.0`) to the GitHub mirror triggers a GitHub Actions workflow that builds a Windows NSIS installer and a Linux AppImage, signs both for the auto-updater, and creates a draft release with the installers and update manifest attached. The macOS versions are built on your own Mac and added to that draft with `scripts/mac-release.sh`. You review the draft, edit the release notes if desired, and publish it.

> **Flatpak:** the same workflow builds a `.flatpak` with `flatpak/build.sh` and attaches it to the draft. It isn't on Flathub and isn't in `latest.json`; users download new versions from the Releases page.

## One-time setup

These steps only need to be done once.

### 1. Signing keys

The Tauri updater requires a key pair. The private key signs each release; the public key is embedded in the app so it can verify updates.

- **Private key**: `~/.tauri/trip-viewer.key`
- **Public key**: `~/.tauri/trip-viewer.key.pub` (also in `src-tauri/tauri.conf.json` under `plugins.updater.pubkey`)

**If you lose the private key, existing installs will never be able to receive updates.** Back it up.

To regenerate (only if needed — this invalidates all existing installs):

```bash
npx tauri signer generate -w ~/.tauri/trip-viewer.key
```

Then update the `pubkey` in `src-tauri/tauri.conf.json` and the GitHub secrets.

### 2. GitHub secrets

Go to [github.com/chrisl8/trip-viewer](https://github.com/chrisl8/trip-viewer) > Settings > Secrets and variables > Actions, and set:

| Secret                               | Value                                          |
| ------------------------------------ | ---------------------------------------------- |
| `TAURI_SIGNING_PRIVATE_KEY`          | Contents of `~/.tauri/trip-viewer.key`         |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | The password you chose when generating the key |

`GITHUB_TOKEN` is provided automatically by GitHub Actions.

### 3. Signing secrets on the Mac that builds releases

`scripts/mac-release.sh` needs Xcode, Rust with both Apple targets (`rustup target add x86_64-apple-darwin aarch64-apple-darwin`), Node, Homebrew and a logged-in `gh`. Then run this once, in Terminal on the Mac's own screen, because exporting the certificate shows a dialog:

```bash
bash scripts/mac-release.sh setup
```

If you have the certificate as a `.p12` file, add its path to the end, and it works over ssh too. It asks for the Apple ID, an app-specific password, and the updater key with its password.

The secrets are stored in `~/.trip-viewer-release`, not in the login keychain, which ssh can't use. Anything running under your account on that Mac can use them. Run setup again after changing any of them. To remove them, delete that folder.

### 4. Rotating the updater signing key

**Rotation invalidates auto-update for every existing install.** A shipped binary embeds one pubkey forever; the new key's signatures cannot be verified by anything built with the old pubkey. So only rotate when you must (lost key, compromised key, or cleaning up a broken deployment like v0.1.14 — see commit `4e97198`), and plan the rollout:

1. Generate the new keypair with `npx tauri signer generate -w ~/.tauri/trip-viewer.key -f`.
2. Replace the `pubkey` in `src-tauri/tauri.conf.json` with the contents of the new `.key.pub`.
3. Update both GitHub secrets (`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) **before** pushing the config change, and run `mac-release.sh setup` again.
4. Before tagging the first release with the new key, run `bash scripts/check-signing-key.sh` locally (or rely on the release-workflow preflight) to confirm key and config agree. The preflight fails the release job in seconds if they don't.
5. The first release after rotation must include a manual-reinstall callout in its GitHub Release notes — existing installs cannot auto-update across the rotation. Suggested wording:
   > **One-time manual update required if you are on an older build.** The auto-updater signing key was rotated; your current install can't verify new signatures. Download the installer below and run it once; auto-updates will work normally from that point on.

## Before tagging: pre-flight check

The full list is in [TESTING.md](TESTING.md#before-a-release).

Two workflows run automatically on pushes to `main` and on PRs. Before tagging, `Build and test` must be green on `main`, and so must the latest `Verify updater (dry run)`, which only runs when the updater files change. A new push cancels older runs of the same workflow on that branch.

**`Build and test`** compiles the app and runs clippy and all tests on Windows and Linux. It skips changes that only touch Markdown files, and it doesn't build installers. See [github.com/chrisl8/trip-viewer/actions/workflows/ci.yml](https://github.com/chrisl8/trip-viewer/actions/workflows/ci.yml).

**Mac checks** run on your own Mac, because GitHub often has none free. `npm run release` runs them before it changes anything, and stops if they fail. If you work on another computer, tell it once per clone which Mac to use over ssh:

```bash
git config tripviewer.mac <ssh name>
```

Without a Mac, release with `npm run release <version> -- --skip-mac-tests`. Contributors never need one.

To run them yourself:

```bash
bash scripts/mac-test.sh main
```

It downloads that branch from GitHub into a temporary folder, runs clippy and all tests, checks that the Intel target compiles, and ends with `ALL MAC CHECKS PASSED`. It takes about two minutes. It needs Rust with both Apple targets and Node, but no signing secrets.

Nothing starts them for a pull request, so run them before merging one, with `refs/pull/<number>/merge` in place of `main`. That runs its code under your account on the Mac that holds the signing secrets, so read a stranger's pull request first.

**Playback, imports, deletes, merges and exports** in the real app aren't covered by any of the above: none of them opens it. If you have the private test footage, run these on Linux before tagging. The first plays a real trip in a virtual display, at full speed and as on slower computers, and takes about 7 minutes. The second imports a card, deletes and merges trips and exports a clip, and takes about a minute:

```bash
python3 scripts/playback-test.py
python3 scripts/library-test.py
```

`npm run release` runs the second one by itself, and stops if it fails. They must end with `ALL PLAYBACK CHECKS PASSED` and `ALL LIBRARY CHECKS PASSED`.

**Updating** libraries made by old releases is tested by `python3 scripts/update-test.py`, in about a minute. `npm run release` runs it too. It must end with `ALL UPDATE CHECKS PASSED`.

**The finished AppImage and Flatpak** are tested once the draft release has them, and before you publish it, in about 4 minutes:

```bash
python3 scripts/package-test.py vX.Y.Z
```

It downloads both, and must end with `ALL PACKAGE CHECKS PASSED`. To know before tagging, build them with `bash scripts/build-appimage.sh` and `bash flatpak/build.sh`, and give it the two files.

**`Verify updater (dry run)`** runs when `scripts/verify-updater.sh`, `scripts/check-signing-key.sh`, `src-tauri/tauri.conf.json` or the workflow itself changes. You can also start it by hand from the Actions tab. It makes two checks:

- Signs and verifies a throwaway stub artifact end-to-end via `scripts/verify-updater.sh`.
- Exercises `scripts/check-signing-key.sh` against a throwaway tauri-generated keypair — the same script the release workflow runs against the real GitHub secret before building.

If that job is green on `main`, both the preflight and the post-build verify step on a tag push will also be green. Check it at [github.com/chrisl8/trip-viewer/actions/workflows/verify-dry-run.yml](https://github.com/chrisl8/trip-viewer/actions/workflows/verify-dry-run.yml) before tagging.

**`Flatpak`** doesn't run on pushes. After changing `flatpak/` or anything the sandbox affects, run it by hand from the Actions tab and download the artifact to test. A new GNOME runtime comes out about every six months; update the version in both `flatpak/build.sh` and `.github/workflows/flatpak.yml`.

You can also run the post-build verify locally after `npm run tauri build`:

```bash
bash scripts/verify-updater.sh
```

This auto-detects the bundle for your platform and verifies it against the pubkey in `src-tauri/tauri.conf.json`. It will download minisign on the fly if you don't have it installed.

## How to cut a release

From a clean working tree on `main`:

```bash
npm run release patch      # 0.1.4 → 0.1.5
npm run release minor      # 0.1.4 → 0.2.0
npm run release major      # 0.1.4 → 1.0.0
npm run release 0.2.0-rc1  # explicit version
```

That single command:

1. Verifies the working tree is clean and you're on `main`
2. Updates `package.json` and `package-lock.json` with the new version
3. Updates `src-tauri/Cargo.toml` (Tauri reads its version from `package.json` automatically via `"version": "../package.json"` in `tauri.conf.json`)
4. Runs `cargo check` to refresh `Cargo.lock`
5. Commits all four files with message `Bump version to X.Y.Z`
6. Creates the annotated tag `vX.Y.Z`
7. Pushes the commit and tag to `origin`

If the working tree is dirty or you're on the wrong branch, the script bails before making any changes.

### Wait for the build

The Action takes ~7-8 minutes. Monitor it at [github.com/chrisl8/trip-viewer/actions](https://github.com/chrisl8/trip-viewer/actions).

### Build the macOS versions

Run this on the Mac as soon as the tag is on GitHub. It doesn't need to wait for the Action:

```bash
bash scripts/mac-release.sh build vX.Y.Z --upload
```

It builds, signs, notarizes and checks the Apple Silicon and Intel versions. Then it waits for GitHub's Windows and Linux builds, adds the Mac files to the draft, and adds the Mac entries to `latest.json`. **Don't publish before it says "Added to the draft"**, or Mac users won't be offered the update. Without `--upload`, it changes nothing on GitHub and leaves the files in `~/.trip-viewer-release/vX.Y.Z`.

If you re-run the release Action afterwards, run this again too.

### Review and publish

The Action creates a **draft release**. Go to [github.com/chrisl8/trip-viewer/releases](https://github.com/chrisl8/trip-viewer/releases), edit the release notes if desired, and click **Publish release**.

**Credit everyone whose code is in the release.** Thank them by GitHub name next to their change, and list them under a **Contributors** heading near the top of the notes. Add new people to Contributors in the README, and to the line above its screenshot, before tagging. To see who they are:

```bash
git shortlog -sn vPREVIOUS..main
```

Commits don't always show the GitHub name, so check the pull request. Include people whose pull request was reworked instead of merged.

Credit people who shared samples, tested or suggested a change too. Look through the issues for them, because the commits don't name them.

The draft will have these assets attached:

**Windows:**

- `Trip Viewer_X.Y.Z_x64-setup.exe` — the NSIS installer
- `Trip Viewer_X.Y.Z_x64-setup.exe.sig` — updater signature

**Linux:**

- `Trip.Viewer_X.Y.Z_amd64.AppImage` — the AppImage (single-file binary, GStreamer plugins bundled)
- `Trip.Viewer_X.Y.Z_amd64.AppImage.sig` — updater signature
- `trip-viewer_X.Y.Z_x86_64.flatpak` — the Flatpak, added last, once the other builds have finished

**macOS** (from `mac-release.sh`):

- `Trip.Viewer_X.Y.Z_aarch64.dmg` and `Trip.Viewer_X.Y.Z_x64.dmg` — Apple Silicon and Intel
- `Trip.Viewer_aarch64.app.tar.gz` and `Trip.Viewer_x64.app.tar.gz`, each with a `.sig` — used by the auto-updater

**Shared:**

- `latest.json` — auto-update manifest (8 entries: two each for Windows, Linux, Apple Silicon and Intel)

## How the auto-updater works

When the app starts, it fetches `latest.json` from:

```
https://github.com/chrisl8/trip-viewer/releases/latest/download/latest.json
```

If a newer version is available, a toast notification appears in the bottom-right corner with an "Update & Restart" button. The update is verified against the public key before installing.

The updater only checks published (non-draft) releases.

On Linux (AppImage), the updater downloads the new AppImage, replaces the current binary on disk, and restarts. This works when the user launched the AppImage from a writable location; if it was installed read-only (e.g. inside `/opt` or via an integration tool), the updater will surface the error and the user can download manually from the Releases page. Inside the Flatpak, which can't replace itself, the button is "Download" and opens the Releases page.

## Code signing (future)

The installer is currently unsigned, so Windows SmartScreen shows a warning on first install. Once there are a few public releases:

1. Apply at [signpath.org](https://signpath.org) for free open-source code signing
2. Once approved, add their GitHub Action step to `.github/workflows/release.yml`
3. Configure `certificateThumbprint` in `src-tauri/tauri.conf.json` under `bundle.windows`

Alternative: [Certum open-source code signing](https://certum.store/open-source-code-signing-code.html) (~25 EUR/year).

## Troubleshooting

### "Wrong password for that key"

The `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` GitHub secret doesn't match the password used when generating the key. GitHub secrets cannot be empty strings — if you need a passwordless key, regenerate with a real password.

### Action fails during build

Check the Actions log. Common causes:

- Rust compilation errors (test locally with `npm run tauri build` first)
- Missing GitHub secrets
- Tag doesn't match a commit that exists on the GitHub mirror

### SmartScreen warning on install

Expected until code signing is set up. Users click "More info" > "Run anyway". This goes away once the app builds SmartScreen reputation (or after code signing is added).

### Installer is very large

The NSIS installer should be ~3-6 MB. If it's much larger, check that `bundle.targets` in `tauri.conf.json` is set to `["nsis", "appimage"]` and not `"all"` (which would include MSI with embedded WebView2 at ~130 MB).

### Linux build fails on the GitHub runner

The Ubuntu job in `.github/workflows/release.yml` runs `scripts/ci-linux-deps.sh`, which installs `webkit2gtk-4.1`, `gstreamer1.0-libav`, `gstreamer1.0-plugins-bad`, and the rest of Tauri's Linux build deps before running `tauri-action`. If the build fails during system-dep install, check whether the base Ubuntu image version still ships WebKit2GTK 4.1 — Tauri v2 needs 4.1, not the older 4.0. As of this release we target `ubuntu-22.04`.

`scripts/ci-libpulse.sh` then builds a newer PulseAudio library for the AppImage, and downloads its source from freedesktop.org. If that site is down, run the job again later. Don't leave the step out: without it, the first video stands still after Play.

### AppImage won't start on user's machine

If a user reports the AppImage exits immediately or complains about missing libraries, the most common causes are:

- No `libfuse2` on their system (required to mount the AppImage). On modern Ubuntu: `sudo apt install libfuse2`.
- Missing `gstreamer1.0-libav` — this one the app itself catches via the HEVC support gate and shows an install hint.
- Very old distro without WebKit2GTK 4.1 available — out of scope; we don't ship older Ubuntu LTS targets.
