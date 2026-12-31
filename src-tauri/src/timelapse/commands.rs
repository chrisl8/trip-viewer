//! Tauri IPC commands for the timelapse pipeline. Structure mirrors
//! `scans::commands`: `start_*` spawns a blocking worker and returns
//! immediately; `cancel_*` flips the shared cancel flag.

use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::app_settings::AppSettingsHandle;
use crate::archive::{require_db, ArchiveSlot};
use crate::db;
use crate::error::AppError;
use crate::timelapse::coverage::{self, TripCoverage};
use crate::timelapse::concurrency::{detect_recommended_concurrency, MAX_CONCURRENCY};
use crate::timelapse::ffmpeg::{self, Encoder};
use crate::timelapse::types::{Channel, FfmpegCapabilities, JobScope, Tier};
use crate::timelapse::worker::{new_cancel_flag, run_timelapse_loop, SharedWorkerState};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelapseSettings {
    pub ffmpeg_path: Option<String>,
    pub capabilities: Option<FfmpegCapabilities>,
}

#[tauri::command]
pub async fn get_timelapse_settings(
    settings: State<'_, AppSettingsHandle>,
) -> Result<TimelapseSettings, AppError> {
    // A Flatpak comes with ffmpeg, so there's nothing for the user to set up.
    if crate::flatpak::is_flatpak() && settings.read().ffmpeg_path.is_none() {
        let path = crate::flatpak::RUNTIME_FFMPEG.to_string();
        if let Err(e) = test_ffmpeg(path, settings.clone()).await {
            eprintln!("[timelapse] the Flatpak runtime's ffmpeg doesn't work: {e}");
        }
    }
    let s = settings.read();
    let capabilities = match (s.ffmpeg_version, s.nvenc_hevc) {
        (Some(v), Some(n)) => Some(FfmpegCapabilities {
            version: v,
            nvenc_hevc: n,
            hardware_encoder: s.ffmpeg_hardware_encoder,
            additional_encoder: None,
            scale_cuda: false,
        }),
        _ => None,
    };
    Ok(TimelapseSettings {
        ffmpeg_path: s.ffmpeg_path,
        capabilities,
    })
}

/// Erase the cached ffmpeg path and capability flags. Used by the
/// FfmpegConfig modal's Clear button — lets the user disable timelapse
/// encoding (e.g. switching to a machine without ffmpeg) and exposes the
/// "not configured" UI path for testing.
#[tauri::command]
pub async fn clear_timelapse_settings(
    settings: State<'_, AppSettingsHandle>,
) -> Result<(), AppError> {
    settings.update(|s| {
        s.ffmpeg_path = None;
        s.ffmpeg_version = None;
        s.nvenc_hevc = None;
        s.ffmpeg_hardware_encoder = None;
    })
}

/// macOS only: returns true if the file at `path` carries the
/// `com.apple.quarantine` extended attribute. Frontend calls this
/// after `test_ffmpeg` fails to decide whether to offer the
/// "clear quarantine" recovery path. Returns false on every other
/// platform so the frontend can call it unconditionally.
#[tauri::command]
pub async fn is_ffmpeg_quarantined(path: String) -> Result<bool, AppError> {
    #[cfg(target_os = "macos")]
    {
        Ok(ffmpeg::has_quarantine_attr(&path))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Ok(false)
    }
}

/// macOS only: strips `com.apple.quarantine` from the file at `path`
/// so Gatekeeper will let it run. Equivalent to right-clicking the
/// binary in Finder and choosing Open. The user has to click a button
/// to invoke this; the app never strips xattrs silently.
#[tauri::command]
pub async fn clear_ffmpeg_quarantine(path: String) -> Result<(), AppError> {
    #[cfg(target_os = "macos")]
    {
        let metadata = std::fs::metadata(&path)
            .map_err(|e| AppError::Internal(format!("cannot stat {path}: {e}")))?;
        if !metadata.is_file() {
            return Err(AppError::Internal(format!(
                "{path} is not a regular file"
            )));
        }
        ffmpeg::clear_quarantine_attr(&path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(AppError::Internal(
            "clear_ffmpeg_quarantine is only available on macOS".into(),
        ))
    }
}

/// Run `ffmpeg -version` and `-encoders` on the given path, cache the
/// result to per-machine settings, and return it. The frontend's
/// "Test" button calls this.
#[tauri::command]
pub async fn test_ffmpeg(
    path: String,
    settings: State<'_, AppSettingsHandle>,
) -> Result<FfmpegCapabilities, AppError> {
    let probe_path = path.clone();
    let caps = tauri::async_runtime::spawn_blocking(move || ffmpeg::probe_ffmpeg(&probe_path))
        .await
        .map_err(|error| AppError::Internal(format!("FFmpeg probe failed: {error}")))??;
    let caps_for_save = caps.clone();
    settings.update(move |s| {
        s.ffmpeg_path = Some(path);
        s.ffmpeg_version = Some(caps_for_save.version);
        s.nvenc_hevc = Some(caps_for_save.nvenc_hevc);
        s.ffmpeg_hardware_encoder = caps_for_save.hardware_encoder;
    })?;
    Ok(caps)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartTimelapseArgs {
    pub trip_ids: Option<Vec<String>>,
    pub tiers: Vec<Tier>,
    pub channels: Vec<Channel>,
    pub scope: JobScope,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelapseStarted {
    /// NVENC worked when ffmpeg was set up but not now, so this run uses
    /// the much slower CPU encoder.
    pub gpu_fell_back: bool,
}

/// Kick off a background timelapse run. Returns immediately; progress
/// arrives via `timelapse:start` / `timelapse:progress` / `timelapse:done`
/// events. Errors if ffmpeg is not yet configured or another run is
/// already active.
#[tauri::command]
pub async fn start_timelapse(
    args: StartTimelapseArgs,
    app: AppHandle,
    slot: State<'_, ArchiveSlot>,
    settings: State<'_, AppSettingsHandle>,
    worker_state: State<'_, SharedWorkerState>,
) -> Result<TimelapseStarted, AppError> {
    let db = require_db(&slot)?;
    // Checked again when the run is claimed below; this avoids testing the
    // GPU while another run is using it.
    if worker_state
        .lock()
        .map_err(|_| AppError::Internal("timelapse worker state poisoned".into()))?
        .running
    {
        return Err(AppError::Internal("timelapse already running".into()));
    }
    let s = settings.read();
    let ffmpeg_path = s.ffmpeg_path.ok_or_else(|| {
        AppError::Internal("ffmpeg not configured — set path in settings first".into())
    })?;
    // Revalidate here too: old settings may say "NVENC available" merely
    // because the binary listed it, or the GPU/driver may have changed.
    let probe_path = ffmpeg_path.clone();
    let caps = tauri::async_runtime::spawn_blocking(move || ffmpeg::probe_ffmpeg(&probe_path))
        .await
        .map_err(|error| AppError::Internal(format!("FFmpeg probe failed: {error}")))??;
    // The failure may be temporary, so keep the saved result: the next run
    // tests again and can still tell the user if it falls back. Only the
    // Test button turns NVENC off for good.
    let gpu_fell_back = (s.nvenc_hevc == Some(true) || s.ffmpeg_hardware_encoder.is_some())
        && !caps.nvenc_hevc && caps.hardware_encoder.is_none();
    if !gpu_fell_back {
        let refreshed = caps.clone();
        settings.update(move |s| {
            s.ffmpeg_version = Some(refreshed.version);
            s.nvenc_hevc = Some(refreshed.nvenc_hevc);
            s.ffmpeg_hardware_encoder = refreshed.hardware_encoder;
        })?;
    }
    let concurrency_override = s.timelapse_max_concurrent_jobs.map(|n| n as usize);

    // Concurrency: explicit override wins, otherwise auto-detect from
    // hardware. Both paths get clamped to `1..=MAX_CONCURRENCY` so a
    // garbage setting can't crash the worker pool or exhaust GPU
    // sessions.
    let encoder = Encoder::pick(&caps);
    let concurrency = concurrency_override
        .unwrap_or_else(|| detect_recommended_concurrency(encoder))
        .clamp(1, MAX_CONCURRENCY);
    eprintln!(
        "[timelapse] starting: encoder={} concurrency={}",
        encoder.as_str(),
        concurrency
    );

    let cancel = {
        let mut state = worker_state
            .lock()
            .map_err(|_| AppError::Internal("timelapse worker state poisoned".into()))?;
        if state.running {
            return Err(AppError::Internal("timelapse already running".into()));
        }
        let flag = new_cancel_flag();
        state.running = true;
        state.cancel = Some(flag.clone());
        flag
    };

    let app_clone = app.clone();
    let db_clone = db.clone();
    let state_clone: SharedWorkerState = (*worker_state).clone();
    let archive_root = db.archive_root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        // Refresh the trip/segment tables from disk before encoding so
        // newly imported (or hand-copied) files show up in the work
        // list. Without this, users had to remember to click Scan
        // before Timelapse; new trips were silently skipped because
        // build_work_list reads from the `trips` table.
        //
        // Failure here is logged but not fatal: a stale library
        // (e.g. archive drive unplugged) still has whatever rows the
        // last successful scan left behind, and the encode can run on
        // those rather than refusing to do anything.
        let _ = app_clone.emit("timelapse:scanning", true);
        let scan_started_ms = chrono::Utc::now().timestamp_millis();
        match crate::scan::scan_folder_sync(&archive_root, &archive_root) {
            Ok(result) => {
                if let Ok(mut conn) = db_clone.lock() {
                    if let Err(e) = crate::db::segments::persist_and_gc(
                        &mut conn,
                        &result.trips,
                        scan_started_ms,
                        &archive_root,
                    ) {
                        eprintln!("[timelapse] pre-scan persist_and_gc failed: {e}");
                    }
                }
            }
            Err(e) => {
                eprintln!("[timelapse] pre-scan failed (continuing with existing DB rows): {e}");
            }
        }
        // The scan may have just noticed that originals are gone.
        if let Err(e) = super::cleanup::drop_unretryable_failures(&db_clone) {
            eprintln!("[timelapse] drop_unretryable_failures failed: {e}");
        }
        let _ = app_clone.emit("timelapse:scanning", false);

        run_timelapse_loop(
            app_clone,
            db_clone,
            state_clone,
            cancel,
            args.trip_ids,
            args.tiers,
            args.channels,
            args.scope,
            ffmpeg_path,
            caps,
            concurrency,
        );
    });

    Ok(TimelapseStarted { gpu_fell_back })
}

#[tauri::command]
pub async fn cancel_timelapse(
    worker_state: State<'_, SharedWorkerState>,
) -> Result<(), AppError> {
    let state = worker_state
        .lock()
        .map_err(|_| AppError::Internal("timelapse worker state poisoned".into()))?;
    if let Some(flag) = state.cancel.as_ref() {
        flag.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// Move every orphan timelapse file under `<archive>/Timelapses/` to
/// trash. An orphan is a file named `{trip_id}_{tier}_{channel}.mp4`
/// where `trip_id` matches no row in `timelapse_jobs` — i.e. nothing
/// in the app references it. Files go to the OS trash so the user can
/// recover them if needed.
#[tauri::command]
pub async fn prune_orphan_timelapse_files(
    slot: State<'_, ArchiveSlot>,
) -> Result<crate::timelapse::cleanup::PruneSummary, AppError> {
    let db = require_db(&slot)?;
    crate::timelapse::cleanup::prune_orphan_timelapse_files(&db)
}

/// Read-only orphan count. Used by the frontend to decide whether to
/// surface the Prune button with a "needs attention" badge — without
/// this hint, users had no signal that orphans were sitting on disk.
#[tauri::command]
pub async fn count_orphan_timelapse_files(
    slot: State<'_, ArchiveSlot>,
) -> Result<u64, AppError> {
    let db = require_db(&slot)?;
    crate::timelapse::cleanup::count_orphan_timelapse_files(&db)
}

#[tauri::command]
pub async fn list_timelapse_jobs(
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<db::timelapse_jobs::TimelapseJobRow>, AppError> {
    let db = require_db(&slot)?;
    let archive_root = db.archive_root().to_path_buf();
    let conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    let mut rows = db::timelapse_jobs::list_all(&conn)?;
    // output_path is stored archive-relative (forward slashes). Rejoin
    // with the current archive root before handing rows to the frontend
    // so the video server gets an absolute filesystem path it can open.
    // Path::join naturally passes any legacy absolute value through
    // unchanged, which keeps un-migrated DBs functional in dev builds.
    for row in rows.iter_mut() {
        if let Some(rel) = row.output_path.as_deref() {
            row.output_path = Some(
                crate::paths::from_archive_relative(rel, &archive_root)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    Ok(rows)
}

/// Timelapse completeness for each trip, checked live against the disk.
/// Drives the delete-originals confirmations.
#[tauri::command]
pub async fn trip_timelapse_coverage(
    trip_ids: Vec<String>,
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<TripCoverage>, AppError> {
    let db = require_db(&slot)?;
    let archive_root = db.archive_root().to_path_buf();
    let conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    coverage::assess_trips(&conn, &archive_root, &trip_ids)
}
