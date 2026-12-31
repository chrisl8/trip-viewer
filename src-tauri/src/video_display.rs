//! User-facing choices for how WebKitGTK gets video onto the screen (Linux).
//!
//! WebKit only takes these as environment variables, read once while it
//! starts. They used to be something users had to discover and set
//! themselves, and a stale one made 4K playback choppy for months with
//! nothing in the app pointing at it. So they are normal settings here:
//! `prepare_environment` turns them into environment variables at the very
//! start of `main`, which is why every change needs a restart.
//!
//! Three rules shape this module:
//!
//! - **A variable the user set always wins.** Restarting the app hands our
//!   own variables to the next process, so we list them in `OWN_VARS` and
//!   clear them first. Otherwise they'd look like the user's.
//! - **A bad choice must undo itself.** The wrong value can blank the whole
//!   window, including the settings page. A changed choice is on trial until
//!   the user confirms it can be seen; an unconfirmed one is reverted on the
//!   next start (see `begin_launch`).
//! - **`--safe-video` always gets a usable window**, whatever is saved.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::app_settings::{AppSettings, AppSettingsHandle};
use crate::error::AppError;

const DRAWING_VAR: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
const FRAMES_VAR: &str = "WEBKIT_GST_DMABUF_SINK_DISABLED";
/// Comma-separated names of the variables above that this app set itself.
const OWN_VARS: &str = "TRIPVIEWER_VIDEO_ENV";
const SAFE_FLAG: &str = "--safe-video";

/// How WebKit draws the window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowDrawing {
    #[default]
    Auto,
    /// WebKit's DMA-BUF renderer.
    Fast,
    /// Draw without it. Much slower for 4K video, but works where the
    /// DMA-BUF renderer shows a blank window.
    Compatible,
}

/// How decoded video frames reach the window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VideoFrames {
    #[default]
    Auto,
    /// Copy each frame, so the decoder can't reuse one still on screen.
    Copy,
    /// Hand over the decoder's own buffers without copying.
    Direct,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VideoDisplay {
    pub window_drawing: WindowDrawing,
    pub video_frames: VideoFrames,
}

/// A changed choice the user hasn't confirmed yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    pub previous: VideoDisplay,
    /// Whether the app has already started once with the new choice.
    #[serde(default)]
    pub started: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Launch {
    Normal,
    /// Running with a new choice that needs confirming.
    Trial,
    /// The new choice was never confirmed, so it was undone.
    Reverted,
    /// Started with `--safe-video`; saved choices are ignored.
    Safe,
}

/// What this process started with. Never changes while it runs.
#[derive(Debug, Clone)]
struct Started {
    launch: Launch,
    auto: VideoDisplay,
    in_use: VideoDisplay,
    drawing_override: Option<String>,
    frames_override: Option<String>,
}

static STARTED: OnceLock<Started> = OnceLock::new();

/// Move an unconfirmed choice along at startup: first start tries it, a
/// second one means it was never confirmed.
fn begin_launch(settings: &mut AppSettings, safe: bool) -> Launch {
    let launch = match settings.video_display_trial {
        Some(trial) if safe || trial.started => {
            settings.video_display = trial.previous;
            settings.video_display_trial = None;
            Launch::Reverted
        }
        Some(ref mut trial) => {
            trial.started = true;
            Launch::Trial
        }
        None => Launch::Normal,
    };
    if safe {
        Launch::Safe
    } else {
        launch
    }
}

/// Save a new choice, putting it on trial if it would change anything
/// compared to the confirmed one.
fn choose(settings: &mut AppSettings, choice: VideoDisplay, auto: VideoDisplay) {
    let confirmed = settings
        .video_display_trial
        .map_or(settings.video_display, |t| t.previous);
    settings.video_display = choice;
    settings.video_display_trial = (resolve(choice, auto) != resolve(confirmed, auto)).then_some(Trial {
        previous: confirmed,
        started: false,
    });
}

/// The choices behind "Automatic" on this machine.
///
/// The blank window has only been seen with NVIDIA's driver under X11. The
/// AppImage is left alone: it bundles its own WebKit and forces X11 even on
/// Wayland, so the same check there would slow down users who are fine.
fn automatic(nvidia: bool, x11: bool, appimage: bool) -> VideoDisplay {
    VideoDisplay {
        window_drawing: if nvidia && x11 && !appimage {
            WindowDrawing::Compatible
        } else {
            WindowDrawing::Fast
        },
        video_frames: VideoFrames::Copy,
    }
}

fn resolve(choice: VideoDisplay, auto: VideoDisplay) -> VideoDisplay {
    VideoDisplay {
        window_drawing: match choice.window_drawing {
            WindowDrawing::Auto => auto.window_drawing,
            other => other,
        },
        video_frames: match choice.video_frames {
            VideoFrames::Auto => auto.video_frames,
            other => other,
        },
    }
}

/// Whether GTK will talk to an X server, including XWayland.
fn uses_x11(gdk_backend: Option<&str>, wayland_display: Option<&str>) -> bool {
    match gdk_backend.and_then(|b| b.split(',').next()) {
        Some("x11") => true,
        Some("wayland") => false,
        _ => wayland_display.is_none_or(str::is_empty),
    }
}

/// Set WebKit's variables from the saved settings. Must run in `main` while
/// single-threaded, before anything starts GTK or WebKit.
#[cfg(target_os = "linux")]
pub fn prepare_environment() {
    use std::env;

    if let Ok(ours) = env::var(OWN_VARS) {
        for name in ours.split(',').filter(|n| [DRAWING_VAR, FRAMES_VAR].contains(n)) {
            env::remove_var(name);
        }
        env::remove_var(OWN_VARS);
    }

    let safe = env::args_os().skip(1).any(|a| a == SAFE_FLAG);
    let mut settings = AppSettings::default();
    let mut launch = if safe { Launch::Safe } else { Launch::Normal };
    if let Some(dir) = app_data_dir() {
        let handle = AppSettingsHandle::load(&dir);
        settings = handle.read();
        if settings.video_display_trial.is_some() {
            launch = begin_launch(&mut settings, safe);
            let (display, trial) = (settings.video_display, settings.video_display_trial);
            if let Err(e) = handle.update(|s| {
                s.video_display = display;
                s.video_display_trial = trial;
            }) {
                eprintln!("[video-display] could not save settings: {e}");
            }
        }
    }

    let user_var = |name: &str| {
        if safe {
            env::remove_var(name);
        }
        env::var_os(name).map(|v| v.to_string_lossy().into_owned())
    };
    let drawing_override = user_var(DRAWING_VAR);
    let frames_override = user_var(FRAMES_VAR);

    let auto = automatic(
        std::path::Path::new("/proc/driver/nvidia/version").exists(),
        uses_x11(
            env::var("GDK_BACKEND").ok().as_deref(),
            env::var("WAYLAND_DISPLAY").ok().as_deref(),
        ),
        env::var_os("APPIMAGE").is_some(),
    );
    let in_use = if safe {
        VideoDisplay {
            window_drawing: WindowDrawing::Compatible,
            video_frames: VideoFrames::Copy,
        }
    } else {
        resolve(settings.video_display, auto)
    };

    let mut ours = Vec::new();
    if drawing_override.is_none() && in_use.window_drawing == WindowDrawing::Compatible {
        ours.push(DRAWING_VAR);
    }
    if frames_override.is_none() && in_use.video_frames == VideoFrames::Copy {
        ours.push(FRAMES_VAR);
    }
    for name in &ours {
        env::set_var(name, "1");
    }
    if !ours.is_empty() {
        env::set_var(OWN_VARS, ours.join(","));
    }

    let _ = STARTED.set(Started {
        launch,
        auto,
        in_use,
        drawing_override,
        frames_override,
    });
}

/// Same folder Tauri resolves for `app_data_dir`, which isn't available yet
/// this early. The name is the `identifier` in `tauri.conf.json`.
#[cfg(target_os = "linux")]
fn app_data_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))
        .map(|p| p.join(APP_IDENTIFIER))
}

const APP_IDENTIFIER: &str = "com.tripviewer.app";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDisplayInfo {
    launch: Launch,
    saved: VideoDisplay,
    /// What "Automatic" means on this machine.
    auto: VideoDisplay,
    /// What the running app started with, unless overridden below.
    in_use: VideoDisplay,
    /// `NAME=value` when the user's own environment decides instead.
    drawing_override: Option<String>,
    frames_override: Option<String>,
    /// Whether the saved choice differs from what is running.
    needs_restart: bool,
}

fn info(settings: &AppSettings, started: &Started) -> VideoDisplayInfo {
    let next = resolve(settings.video_display, started.auto);
    let show = |name: &str, value: &Option<String>| value.as_ref().map(|v| format!("{name}={v}"));
    VideoDisplayInfo {
        launch: started.launch,
        saved: settings.video_display,
        auto: started.auto,
        in_use: started.in_use,
        drawing_override: show(DRAWING_VAR, &started.drawing_override),
        frames_override: show(FRAMES_VAR, &started.frames_override),
        needs_restart: (started.drawing_override.is_none()
            && next.window_drawing != started.in_use.window_drawing)
            || (started.frames_override.is_none()
                && next.video_frames != started.in_use.video_frames),
    }
}

/// `None` where these settings don't apply (Windows, macOS).
#[tauri::command]
pub fn get_video_display(settings: State<'_, AppSettingsHandle>) -> Option<VideoDisplayInfo> {
    STARTED.get().map(|s| info(&settings.read(), s))
}

#[tauri::command]
pub fn set_video_display(
    choice: VideoDisplay,
    settings: State<'_, AppSettingsHandle>,
) -> Result<Option<VideoDisplayInfo>, AppError> {
    let Some(started) = STARTED.get() else {
        return Ok(None);
    };
    settings.update(|s| choose(s, choice, started.auto))?;
    Ok(Some(info(&settings.read(), started)))
}

/// The user can see the window, so keep the new choice.
#[tauri::command]
pub fn confirm_video_display(settings: State<'_, AppSettingsHandle>) -> Result<(), AppError> {
    settings.update(|s| s.video_display_trial = None)
}

/// Restart to apply a change. Also how an unconfirmed change is undone:
/// `begin_launch` reverts it when the app starts again.
#[tauri::command]
pub fn restart_for_video_display(
    app: tauri::AppHandle,
    import: State<'_, crate::import::ImportState>,
    scans: State<'_, crate::scans::worker::SharedWorkerState>,
    timelapse: State<'_, crate::timelapse::worker::SharedWorkerState>,
) -> Result<(), AppError> {
    let busy = import.is_running()
        || scans.lock().is_ok_and(|s| s.running)
        || timelapse.lock().is_ok_and(|s| s.running);
    if busy {
        return Err(AppError::Internal(
            "an import, scan or timelapse is running, so the app can't restart yet".into(),
        ));
    }
    restart(&app)
}

/// Replace this process in place rather than starting a second one, so
/// whatever launched the app (`tauri dev`, the AppImage runtime) keeps
/// tracking it.
#[cfg(target_os = "linux")]
fn restart(app: &tauri::AppHandle) -> Result<(), AppError> {
    use std::os::unix::process::CommandExt;
    use tauri_plugin_window_state::AppHandleExt;

    if let Err(e) = app.save_window_state(crate::window_state_flags()) {
        eprintln!("[video-display] could not save window state: {e}");
    }
    crate::window_size::save(app);
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_default();
    // `--safe-video` was for getting here; keeping it would ignore the
    // choice the user just made.
    let err = std::process::Command::new("/proc/self/exe")
        .arg0(arg0)
        .args(args.filter(|a| a != SAFE_FLAG))
        .exec();
    Err(err.into())
}

#[cfg(not(target_os = "linux"))]
fn restart(_app: &tauri::AppHandle) -> Result<(), AppError> {
    Err(AppError::Internal(
        "video display settings only apply on Linux".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTO: VideoDisplay = VideoDisplay {
        window_drawing: WindowDrawing::Fast,
        video_frames: VideoFrames::Copy,
    };
    const COMPATIBLE: VideoDisplay = VideoDisplay {
        window_drawing: WindowDrawing::Compatible,
        video_frames: VideoFrames::Auto,
    };
    const FAST: VideoDisplay = VideoDisplay {
        window_drawing: WindowDrawing::Fast,
        video_frames: VideoFrames::Direct,
    };

    #[test]
    fn confirmed_choice_survives_restarts() {
        let mut s = AppSettings::default();
        choose(&mut s, FAST, AUTO);
        assert_eq!(begin_launch(&mut s, false), Launch::Trial);
        s.video_display_trial = None; // confirmed
        assert_eq!(begin_launch(&mut s, false), Launch::Normal);
        assert_eq!(s.video_display, FAST);
    }

    #[test]
    fn unconfirmed_choice_is_undone_on_the_next_start() {
        let mut s = AppSettings {
            video_display: COMPATIBLE,
            ..Default::default()
        };
        choose(&mut s, FAST, AUTO);
        assert_eq!(begin_launch(&mut s, false), Launch::Trial);
        assert_eq!(s.video_display, FAST);
        assert_eq!(begin_launch(&mut s, false), Launch::Reverted);
        assert_eq!(s.video_display, COMPATIBLE);
        assert_eq!(begin_launch(&mut s, false), Launch::Normal);
    }

    #[test]
    fn changing_twice_before_restarting_still_reverts_to_the_confirmed_choice() {
        let mut s = AppSettings::default();
        choose(&mut s, FAST, AUTO);
        choose(&mut s, COMPATIBLE, AUTO);
        begin_launch(&mut s, false);
        begin_launch(&mut s, false);
        assert_eq!(s.video_display, VideoDisplay::default());
    }

    #[test]
    fn choosing_the_confirmed_value_again_needs_no_trial() {
        let mut s = AppSettings::default();
        choose(&mut s, FAST, AUTO);
        choose(&mut s, VideoDisplay::default(), AUTO);
        assert_eq!(s.video_display_trial, None);
    }

    #[test]
    fn spelling_out_what_automatic_does_needs_no_trial() {
        let mut s = AppSettings::default();
        choose(&mut s, AUTO, AUTO);
        assert_eq!(s.video_display, AUTO);
        assert_eq!(s.video_display_trial, None);
    }

    #[test]
    fn safe_start_undoes_a_choice_that_never_got_confirmed() {
        let mut s = AppSettings::default();
        choose(&mut s, FAST, AUTO);
        assert_eq!(begin_launch(&mut s, true), Launch::Safe);
        assert_eq!(s.video_display, VideoDisplay::default());
        assert_eq!(s.video_display_trial, None);
    }

    #[test]
    fn automatic_is_compatible_only_for_nvidia_on_x11_outside_the_appimage() {
        let drawing = |n, x, a| automatic(n, x, a).window_drawing;
        assert_eq!(drawing(true, true, false), WindowDrawing::Compatible);
        assert_eq!(drawing(true, false, false), WindowDrawing::Fast);
        assert_eq!(drawing(false, true, false), WindowDrawing::Fast);
        assert_eq!(drawing(true, true, true), WindowDrawing::Fast);
        assert_eq!(automatic(false, false, false).video_frames, VideoFrames::Copy);
    }

    #[test]
    fn explicit_choices_beat_automatic() {
        let auto = automatic(true, true, false);
        assert_eq!(resolve(VideoDisplay::default(), auto), auto);
        assert_eq!(resolve(FAST, auto), FAST);
    }

    #[test]
    fn detects_x11() {
        assert!(uses_x11(None, None));
        assert!(uses_x11(None, Some("")));
        assert!(!uses_x11(None, Some("wayland-0")));
        assert!(uses_x11(Some("x11"), Some("wayland-0")));
        assert!(!uses_x11(Some("wayland,x11"), None));
        assert!(uses_x11(Some("*"), None));
    }

    #[test]
    fn restart_is_only_needed_when_something_would_change() {
        let auto = automatic(false, false, false);
        let mut started = Started {
            launch: Launch::Normal,
            auto,
            in_use: auto,
            drawing_override: None,
            frames_override: None,
        };
        let with = |video_display| AppSettings {
            video_display,
            ..Default::default()
        };
        // Same outcome as Automatic, just spelled out.
        assert!(!info(&with(auto), &started).needs_restart);
        assert!(info(&with(COMPATIBLE), &started).needs_restart);
        started.drawing_override = Some("0".into());
        let overridden = info(&with(COMPATIBLE), &started);
        assert!(!overridden.needs_restart);
        assert_eq!(
            overridden.drawing_override.as_deref(),
            Some("WEBKIT_DISABLE_DMABUF_RENDERER=0")
        );
    }

    #[test]
    fn settings_saved_before_this_feature_still_load() {
        let s: AppSettings = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert_eq!(s.video_display, VideoDisplay::default());
        assert_eq!(s.video_display_trial, None);
    }

    #[test]
    fn identifier_matches_the_tauri_config() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], APP_IDENTIFIER);
    }
}
