pub(crate) mod cleanup;
pub(crate) mod config;
pub(crate) mod discovery;
pub(crate) mod diskspace;
pub(crate) mod distribute;
// Event selection for optional events-only SD card imports.
pub(crate) mod events;
pub(crate) mod hasher;
pub(crate) mod logger;
pub(crate) mod stage;
pub(crate) mod types;
pub(crate) mod unfinished;
pub(crate) mod wipe;

use crate::error::AppError;
use config::ImportConfig;
use logger::ImportLogger;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tauri::Emitter;
use types::{
    ImportPhase, ImportPhaseChange, ImportResult, ImportSource, ImportWarning, SourceResult,
    UnknownFileDecision,
};

/// What is being imported, and what may happen to the source.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportKind {
    /// Every file is offered, and the folder is never changed.
    Folder,
    /// Only footage is copied. `delete` is the user's choice to delete it from
    /// the card once it is safely copied. `events_only` leaves everything but
    /// events, and the clips around them, on the card.
    Card { delete: bool, events_only: bool },
}

/// Managed state for the import pipeline.
pub struct ImportState {
    cancel_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    unknown_sender: Arc<Mutex<Option<mpsc::Sender<Vec<UnknownFileDecision>>>>>,
    unknown_receiver: Arc<Mutex<Option<mpsc::Receiver<Vec<UnknownFileDecision>>>>>,
}

impl ImportState {
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn new() -> Self {
        Self {
            cancel_flag: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            unknown_sender: Arc::new(Mutex::new(None)),
            unknown_receiver: Arc::new(Mutex::new(None)),
        }
    }
}

/// Scan for removable drives that look like Wolfbox dashcam SD cards.
#[tauri::command]
pub async fn discover_sources() -> Result<Vec<ImportSource>, AppError> {
    discovery::find_sd_cards()
}

/// Whether the user last chose to keep imported clips on the card.
#[tauri::command]
pub fn get_keep_clips_on_card(
    settings: tauri::State<'_, crate::app_settings::AppSettingsHandle>,
) -> bool {
    settings.read().keep_clips_on_card
}

#[tauri::command]
pub fn set_keep_clips_on_card(
    keep: bool,
    settings: tauri::State<'_, crate::app_settings::AppSettingsHandle>,
) -> Result<(), AppError> {
    settings.update(|s| s.keep_clips_on_card = keep)
}

/// Start the import pipeline in a background thread. `delete_from_card` is
/// required, so a caller that leaves it out gets an error, not a deletion.
#[tauri::command]
pub async fn start_import(
    app: tauri::AppHandle,
    state: tauri::State<'_, ImportState>,
    root_path: String,
    sources: Vec<ImportSource>,
    delete_from_card: bool,
    events_only: bool,
) -> Result<(), AppError> {
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(AppError::ImportAlreadyRunning);
    }

    // SD-card import deletes copied files from the source. Check every source
    // before the pipeline starts, so an overlap can't delete files that are
    // already in the library or let one card be wiped before another is refused.
    let checked = guard_sd_sources(&root_path, &sources)
        .and_then(|()| if events_only { guard_events_only(&sources) } else { Ok(()) });
    if let Err(e) = checked {
        // Release the running flag so the user can choose another library and retry.
        state.running.store(false, Ordering::SeqCst);
        return Err(e);
    }

    // Reset cancel flag
    state.cancel_flag.store(false, Ordering::SeqCst);

    // Set up channel for unknown file decisions
    let (tx, rx) = mpsc::channel::<Vec<UnknownFileDecision>>();
    *state.unknown_sender.lock().map_err(|e| AppError::Internal(e.to_string()))? = Some(tx);
    *state.unknown_receiver.lock().map_err(|e| AppError::Internal(e.to_string()))? = Some(rx);

    let cancel_flag = state.cancel_flag.clone();
    let running = state.running.clone();
    let unknown_receiver = state.unknown_receiver.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let result = run_pipeline(
            &app,
            &cancel_flag,
            &unknown_receiver,
            &root_path,
            &sources,
            ImportKind::Card { delete: delete_from_card, events_only },
        );
        let _ = app.emit("import:complete", &result);
        running.store(false, Ordering::SeqCst);
    });

    Ok(())
}

/// Refuse an events-only import from a camera that doesn't mark its events. It
/// would import nothing, and look as if there was nothing to import. The app
/// doesn't offer it, so this is only a second check.
fn guard_events_only(sources: &[ImportSource]) -> Result<(), AppError> {
    match sources.iter().find(|s| !s.detected_kind.is_some_and(|k| k.marks_events())) {
        None => Ok(()),
        Some(source) => Err(AppError::Internal(format!(
            "Trip Viewer can't tell which clips on {} are events, so it can't import only \
             those. Nothing was imported.",
            source.label
        ))),
    }
}

/// Cancel a running import.
#[tauri::command]
pub async fn cancel_import(
    state: tauri::State<'_, ImportState>,
) -> Result<(), AppError> {
    if !state.running.load(Ordering::SeqCst) {
        return Err(AppError::NoImportRunning);
    }
    state.cancel_flag.store(true, Ordering::SeqCst);
    Ok(())
}

/// Import all video/photo files from an arbitrary folder into the
/// library. Unlike `start_import`, this is non-destructive — the
/// source folder is left intact (no wipe phase). Use case: re-importing
/// footage that arrived via some non-SD-card route (manual backups,
/// recovery via different tools, files received from someone else,
/// archives discovered after the fact).
///
/// Reuses the SD-card pipeline's stage / distribute / unknowns /
/// cleanup phases verbatim — only discovery and wipe are skipped.
/// Hash-while-copy and verified-destination guarantees still apply.
#[tauri::command]
pub async fn start_folder_import(
    app: tauri::AppHandle,
    state: tauri::State<'_, ImportState>,
    root_path: String,
    source_path: String,
) -> Result<(), AppError> {
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(AppError::ImportAlreadyRunning);
    }

    // Resolve library root the same way run_pipeline will, so the
    // self-import guard checks against the actual destination.
    let resolved_root = resolve_library_root(&root_path);

    // Refuse self-import attempts before touching any I/O.
    let source_pb = PathBuf::from(&source_path);
    if let Err(e) = guard_against_self_import(&source_pb, &resolved_root) {
        state.running.store(false, Ordering::SeqCst);
        return Err(e);
    }

    state.cancel_flag.store(false, Ordering::SeqCst);

    let (tx, rx) = mpsc::channel::<Vec<UnknownFileDecision>>();
    *state.unknown_sender.lock().map_err(|e| AppError::Internal(e.to_string()))? = Some(tx);
    *state.unknown_receiver.lock().map_err(|e| AppError::Internal(e.to_string()))? = Some(rx);

    // Synthesize an ImportSource. file_count/total_bytes are populated
    // by the stage phase's own walk; we leave them zero here (the
    // folder-import flow skips the SD-card confirm dialog where they'd
    // be displayed, so the values are unused upstream).
    let label = source_pb
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "folder".to_string());
    let synthetic = ImportSource {
        path: source_path,
        label,
        read_only: false,
        file_count: 0,
        total_bytes: 0,
        detected_kind: None,
        marks_events: false,
    };

    let cancel_flag = state.cancel_flag.clone();
    let running = state.running.clone();
    let unknown_receiver = state.unknown_receiver.clone();
    let sources = vec![synthetic];

    tauri::async_runtime::spawn_blocking(move || {
        let result = run_pipeline(
            &app,
            &cancel_flag,
            &unknown_receiver,
            &root_path,
            &sources,
            ImportKind::Folder,
        );
        let _ = app.emit("import:complete", &result);
        running.store(false, Ordering::SeqCst);
    });

    Ok(())
}

/// Apply the same `<root>/Videos` → `<root>` adjustment that
/// `run_pipeline` does, so callers reasoning about the library root
/// before kicking off the pipeline see the same path the pipeline
/// will actually use.
fn resolve_library_root(root_path: &str) -> PathBuf {
    let given = PathBuf::from(root_path);
    if given
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("Videos"))
        .unwrap_or(false)
    {
        given.parent().unwrap_or(&given).to_path_buf()
    } else {
        given
    }
}

/// Refuse an SD-card import if any of its sources overlaps the library.
/// Takes the library path as the user opened it, which may be the `Videos`
/// subfolder, and compares against the same root the pipeline will use.
fn guard_sd_sources(root_path: &str, sources: &[ImportSource]) -> Result<(), AppError> {
    // Opening `<library>/Videos` still imports into `<library>`; checking the
    // unresolved path could miss a source inside the rest of that library.
    let resolved_root = resolve_library_root(root_path);
    for source in sources {
        // Reuse the folder-import rule so both entry points reject the same,
        // nested, and parent paths, including symlinks that point to them.
        // Its messages are about picking a folder, which nobody did here.
        let path = Path::new(&source.path);
        guard_against_self_import(path, &resolved_root).map_err(|_| {
            let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            let card = source.label.clone();
            if real(&resolved_root).starts_with(real(path)) {
                AppError::LibraryOnCard { card }
            } else {
                AppError::CardInLibrary { card }
            }
        })?;
    }
    Ok(())
}

/// Refuse a folder or SD-card import that would re-import the library into
/// itself: source IS the library root, source is INSIDE the library
/// root, or source CONTAINS the library root. Any of those three
/// would either re-stage already-imported files or stage files into
/// their own destination tree — both produce nonsense.
///
/// Canonicalizes both paths first so `.`, `..`, and symlinks are
/// compared consistently. Falls back to lexical comparison when
/// canonicalization fails (e.g. the path doesn't exist yet).
fn guard_against_self_import(source: &Path, library_root: &Path) -> Result<(), AppError> {
    let src = source
        .canonicalize()
        .unwrap_or_else(|_| source.to_path_buf());
    let root = library_root
        .canonicalize()
        .unwrap_or_else(|_| library_root.to_path_buf());

    if src == root {
        return Err(AppError::Internal(
            "Source folder is the library root — pick a folder outside the library.".into(),
        ));
    }
    if src.starts_with(&root) {
        return Err(AppError::Internal(format!(
            "Source folder is inside the library at {} — pick a folder outside the library.",
            root.display()
        )));
    }
    if root.starts_with(&src) {
        return Err(AppError::Internal(format!(
            "Source folder contains the library at {} — pick a more specific folder.",
            root.display()
        )));
    }
    Ok(())
}

/// Provide decisions for unknown files, unblocking the pipeline.
#[tauri::command]
pub async fn resolve_unknowns(
    state: tauri::State<'_, ImportState>,
    decisions: Vec<UnknownFileDecision>,
) -> Result<(), AppError> {
    let sender = state
        .unknown_sender
        .lock()
        .map_err(|e| AppError::Internal(format!("lock error: {e}")))?;

    match sender.as_ref() {
        Some(tx) => {
            tx.send(decisions)
                .map_err(|e| AppError::Internal(format!("channel send error: {e}")))?;
            Ok(())
        }
        None => Err(AppError::NoImportRunning),
    }
}

// ── Pipeline orchestration ──

/// Run the full import pipeline against one or more sources.
///
/// Imported files are only deleted from a card, only if the user chose that,
/// and only if every check in `may_delete` passes.
fn run_pipeline(
    app: &tauri::AppHandle,
    cancel_flag: &AtomicBool,
    unknown_receiver: &Arc<Mutex<Option<mpsc::Receiver<Vec<UnknownFileDecision>>>>>,
    root_path: &str,
    sources: &[ImportSource],
    kind: ImportKind,
) -> ImportResult {
    // The user opens the Videos folder for playback, but the import root is
    // one level up (where Videos/, Photos/, .staging/, .logs/ live as siblings).
    let given = PathBuf::from(root_path);
    let root = if given
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("Videos"))
        .unwrap_or(false)
    {
        given.parent().unwrap_or(&given).to_path_buf()
    } else {
        given
    };
    let mut results: Vec<SourceResult> = Vec::new();

    // Ensure folder structure
    for d in &["Videos", "Photos", ".staging", ".logs"] {
        let _ = fs::create_dir_all(root.join(d));
    }

    // Set up logging
    let logs_dir = root.join(".logs");
    let mut logger = match ImportLogger::new(&logs_dir) {
        Ok(l) => l,
        Err(e) => {
            return error_result(format!("Failed to create logger: {e}"), None);
        }
    };

    logger.info(&format!("Root path: {root_path}"));
    logger.info(&format!("Sources: {}", sources.len()));
    let log_path = Some(logger.path().to_string_lossy().to_string());

    // Rotate old logs
    ImportLogger::rotate(&logs_dir, Duration::from_secs(30 * 24 * 3600));

    // Load import config
    let mut config = ImportConfig::load(&root);

    // Acquire lock
    let lock_path = root.join(".staging").join(".lock");
    if let Err(e) = acquire_lock(&lock_path) {
        logger.error(&format!("Lock error: {e}"));
        return error_result(e.to_string(), log_path);
    }

    // Phase 0: Pre-flight cleanup
    if let Err(e) = cleanup::cleanup_staging(&root, &config, cancel_flag, app, &mut logger) {
        logger.error(&format!("Pre-flight cleanup failed: {e}"));
        let _ = app.emit("import:warning", ImportWarning {
            message: format!("Pre-flight cleanup failed: {e}"),
            source_label: String::new(),
        });
    }

    // Process each source
    for source in sources {
        if cancel_flag.load(Ordering::Relaxed) {
            results.push(cancelled_result(source));
            continue;
        }

        let sr = process_source(
            source,
            &root,
            &mut config,
            cancel_flag,
            unknown_receiver,
            app,
            &mut logger,
            kind,
        );
        results.push(sr);
        logger.flush();
    }

    // Release lock
    release_lock(&lock_path);
    let stopped = results.iter().any(|r| r.error.is_some());
    logger.info(if stopped { "Import ended with errors" } else { "Import complete" });

    ImportResult {
        sources: results,
        log_path,
    }
}

// Eight arguments is one over clippy's default threshold. Refactoring
// into a context struct would be churn for the call sites without
// improving readability — this function is private and only has two
// callers (the SD-card and folder-import top-level commands).
#[allow(clippy::too_many_arguments)]
fn process_source(
    source: &ImportSource,
    root_path: &Path,
    config: &mut ImportConfig,
    cancel_flag: &AtomicBool,
    unknown_receiver: &Arc<Mutex<Option<mpsc::Receiver<Vec<UnknownFileDecision>>>>>,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
    kind: ImportKind,
) -> SourceResult {
    let mut result = SourceResult {
        source_label: source.label.clone(),
        source_path: source.path.clone(),
        files_staged: 0,
        bytes_staged: 0,
        source_wiped: false,
        kept_on_card: false,
        not_removed: vec![],
        files_left: 0,
        events_only: false,
        clips_left: 0,
        photos_left: 0,
        unreadable: vec![],
        read_only: source.read_only,
        videos_moved: 0,
        photos_moved: 0,
        dups_skipped: 0,
        avis_kept: 0,
        unfinished_trashed: 0,
        unknown_files: 0,
        no_files: false,
        earliest_date: None,
        latest_date: None,
        error: None,
        warnings: vec![],
    };

    // Phase 1: Stage
    // An SD card's settings and other files stay on the card, so only
    // footage is copied. A folder import offers every file.
    let is_card = matches!(kind, ImportKind::Card { .. });
    let events_only = matches!(kind, ImportKind::Card { events_only: true, .. });
    let footage_only = is_card;
    let staged = match stage::stage_source(
        source,
        root_path,
        footage_only,
        cancel_flag,
        events_only,
        app,
        logger,
    ) {
        Ok(m) => m,
        Err(e) => {
            let e = match e {
                AppError::Internal(why) => why,
                e => e.to_string(),
            };
            logger.error(&format!("Import of {} stopped: {e}", source.label));
            result.error = Some(e);
            return result;
        }
    };
    result.unreadable = staged.unreadable;
    result.events_only = events_only;
    result.clips_left = staged.clips_left;
    result.photos_left = staged.photos_left;
    let manifest = staged.manifest;

    if is_card {
        result.files_left = staged.left_out;
    }

    // Before anything is deleted, and even without new clips: the camera
    // overwrites its log, and it may hold routes of clips imported earlier.
    let gps_saved = save_gps_logs(Path::new(&source.path), root_path, app, logger);
    if let Err(e) = &gps_saved {
        let kept = if is_card { " Nothing was removed from the card." } else { "" };
        logger.warn(&format!("Saving the GPS log failed: {e}"));
        result
            .warnings
            .push(format!("The camera's GPS log couldn't be saved: {e}.{kept}"));
    }

    if manifest.is_empty() {
        if result.unreadable.is_empty() {
            result.no_files = true;
        } else {
            result.error = Some("None of the files could be read.".into());
        }
        return result;
    }

    result.files_staged = manifest.len() as u32;
    result.bytes_staged = manifest.iter().map(|e| e.size).sum();

    // Phase 3: Wipe
    let cancelled = cancel_flag.load(Ordering::Relaxed);
    if may_delete(kind, source, &manifest, &result.unreadable, gps_saved.is_ok(), cancelled) {
        match wipe::wipe_source(source, &manifest, cancel_flag, app, logger) {
            Ok(not_removed) => {
                result.source_wiped = not_removed.is_empty();
                result.not_removed = not_removed;
            }
            Err(e) => {
                logger.warn(&format!("Removing imported files failed: {e}"));
                result
                    .warnings
                    .push(format!("Removing imported files from the card failed: {e}"));
            }
        }
    } else if matches!(kind, ImportKind::Card { delete: false, .. }) {
        result.kept_on_card = true;
        logger.info("Nothing was removed from the card: the user chose to keep the files");
    } else if is_card && !result.unreadable.is_empty() {
        logger.info("Nothing was removed from the card: some files couldn't be read");
    } else if is_card && source.read_only {
        logger.info("Skipping wipe: source is read-only");
    }

    // Phase 4+5: Distribute
    if !cancel_flag.load(Ordering::Relaxed) {
        match distribute::distribute_files(
            &manifest, root_path, config, false, cancel_flag, app, logger,
        ) {
            Ok((dr, unknowns)) => {
                result.videos_moved = dr.videos_moved;
                result.photos_moved = dr.photos_moved;
                result.dups_skipped = dr.dups_skipped;
                result.avis_kept = dr.avis_kept;
                result.earliest_date = dr.earliest_date;
                result.latest_date = dr.latest_date;
                result.warnings.extend(dr.warnings);

                // Only for SD cards: a folder import may hold clips someone
                // is keeping on purpose.
                // Not after a failed read either: the card's last clip may be
                // one that was skipped. Nor after importing only events, when it
                // may have stayed on the card.
                if is_card
                    && !events_only
                    && result.unreadable.is_empty()
                    && !cancel_flag.load(Ordering::Relaxed)
                {
                    trash_unfinished(&manifest, &dr.placed_videos, app, logger, &mut result);
                }

                if !unknowns.is_empty() {
                    result.unknown_files =
                        handle_unknowns(&unknowns, root_path, config, unknown_receiver, app, logger);
                }
            }
            Err(e) => {
                logger.error(&format!("Distribute failed: {e}"));
                result.error = Some(format!("Distribute failed: {e}"));
                return result;
            }
        }
    }

    // Phase 6: Cleanup
    let _ = app.emit("import:phase", ImportPhaseChange {
        phase: ImportPhase::Cleanup,
        source_label: source.label.clone(),
        message: format!("Cleaning up staging for {}", source.label),
    });
    if let Err(e) = cleanup::cleanup_source(&source.label, root_path, config, logger) {
        logger.warn(&format!("Cleanup error: {e}"));
        result.warnings.push(format!("Cleanup error: {e}"));
    }

    result
}

/// Whether the imported files may be deleted from the source: only from a card,
/// only if the user chose it, and only if every file was copied and verified,
/// nothing was unreadable, the GPS log is safe, and the import wasn't cancelled.
/// A card with a file that can't be read may be failing, so all of it stays.
fn may_delete(
    kind: ImportKind,
    source: &ImportSource,
    manifest: &[types::FileEntry],
    unreadable: &[String],
    gps_saved: bool,
    cancelled: bool,
) -> bool {
    matches!(kind, ImportKind::Card { delete: true, .. })
        && manifest.iter().all(|e| e.verified)
        && unreadable.is_empty()
        && gps_saved
        && !cancelled
        && !source.read_only
}

/// If the user asked for it, move the clip that was cut off when the card was
/// taken out to the trash.
fn trash_unfinished(
    manifest: &[types::FileEntry],
    placed: &[(String, PathBuf)],
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
    result: &mut SourceResult,
) {
    use tauri::Manager;
    let settings = app.state::<crate::app_settings::AppSettingsHandle>();
    if !settings.read().trash_unfinished_clips {
        return;
    }
    for path in unfinished::find(manifest, placed) {
        match crate::flatpak::move_to_trash(&path) {
            Ok(()) => {
                result.unfinished_trashed += 1;
                logger.info(&format!("Moved unfinished clip to the trash: {}", path.display()));
            }
            Err(e) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let msg = format!("The unfinished clip {name} couldn't be moved to the trash: {e}");
                logger.warn(&msg);
                result.warnings.push(msg);
            }
        }
    }
}

/// Add the camera's GPS log, if it keeps one, to the archive.
fn save_gps_logs(
    source: &Path,
    root_path: &Path,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> Result<(), AppError> {
    use tauri::Manager;
    let Some(rows) = crate::gps::mai70_log::save_logs(source, root_path)? else {
        return Ok(());
    };
    logger.info(&format!("Saved the camera's GPS log: {rows} new rows"));
    if rows > 0 {
        if let Ok(db) = crate::archive::require_db(&app.state::<crate::archive::ArchiveSlot>()) {
            let conn = db
                .lock()
                .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
            crate::db::trip_gps::mark_mai70_stale(&conn)?;
        }
    }
    Ok(())
}

/// Emit unknowns to frontend and block until decisions arrive via channel.
fn handle_unknowns(
    unknowns: &[types::UnknownFile],
    root_path: &Path,
    config: &mut ImportConfig,
    unknown_receiver: &Arc<Mutex<Option<mpsc::Receiver<Vec<UnknownFileDecision>>>>>,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> u32 {
    // Emit unknowns to frontend
    let _ = app.emit("import:unknowns", unknowns);

    // Block until decisions arrive
    let rx_guard = unknown_receiver.lock().ok();
    let decisions = rx_guard
        .as_ref()
        .and_then(|opt| opt.as_ref())
        .and_then(|rx| rx.recv().ok());

    match decisions {
        Some(decisions) => {
            match distribute::apply_unknown_decisions(&decisions, root_path, config, logger) {
                Ok(count) => count,
                Err(e) => {
                    logger.error(&format!("Failed to apply unknown file decisions: {e}"));
                    0
                }
            }
        }
        None => {
            logger.warn("Unknown file channel closed without decisions");
            0
        }
    }
}

fn acquire_lock(path: &Path) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut f) => {
            use std::io::Write;
            let _ = write!(f, "{}", std::process::id());
            Ok(())
        }
        Err(_) => {
            // Lock file exists — check if the owning process is still running.
            // If it's stale (process died), reclaim it.
            if let Ok(contents) = fs::read_to_string(path) {
                if let Ok(pid) = contents.trim().parse::<u32>() {
                    if !is_process_alive(pid) {
                        // Stale lock from a crashed process — reclaim it
                        let _ = fs::remove_file(path);
                        return acquire_lock(path);
                    }
                }
            }
            Err(AppError::Internal(format!(
                "Lock file exists at {} — another import may be running",
                path.display()
            )))
        }
    }
}

/// Check if a process with the given PID is still running.
#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::Foundation::CloseHandle;

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false; // Can't open = not running (or no permission, which means not ours)
    }
    unsafe { CloseHandle(handle) };
    true
}

#[cfg(not(windows))]
fn is_process_alive(pid: u32) -> bool {
    // Signal 0 tests whether the process exists without actually sending a signal.
    // Works on both Linux and macOS (unlike /proc/{pid} which doesn't exist on macOS).
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn release_lock(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        eprintln!("Warning: failed to release lock file {}: {e}", path.display());
    }
}

fn error_result(msg: String, log_path: Option<String>) -> ImportResult {
    ImportResult {
        sources: vec![SourceResult {
            source_label: String::new(),
            source_path: String::new(),
            files_staged: 0,
            bytes_staged: 0,
            source_wiped: false,
            kept_on_card: false,
            not_removed: vec![],
            files_left: 0,
            events_only: false,
            clips_left: 0,
            photos_left: 0,
            unreadable: vec![],
            read_only: false,
            videos_moved: 0,
            photos_moved: 0,
            dups_skipped: 0,
            avis_kept: 0,
            unfinished_trashed: 0,
            unknown_files: 0,
            no_files: false,
            earliest_date: None,
            latest_date: None,
            error: Some(msg),
            warnings: vec![],
        }],
        log_path,
    }
}

fn cancelled_result(source: &ImportSource) -> SourceResult {
    SourceResult {
        source_label: source.label.clone(),
        source_path: source.path.clone(),
        files_staged: 0,
        bytes_staged: 0,
        source_wiped: false,
        kept_on_card: false,
        not_removed: vec![],
        files_left: 0,
        events_only: false,
        clips_left: 0,
        photos_left: 0,
        unreadable: vec![],
        read_only: source.read_only,
        videos_moved: 0,
        photos_moved: 0,
        dups_skipped: 0,
        avis_kept: 0,
        unfinished_trashed: 0,
        unknown_files: 0,
        no_files: false,
        earliest_date: None,
        latest_date: None,
        error: Some("Cancelled by user".into()),
        warnings: vec![],
    }
}

#[cfg(test)]
mod folder_import_tests {
    use super::*;
    use std::fs;

    fn unique_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        std::env::temp_dir().join(format!(
            "tripviewer-folderimport-{tag}-{}-{}",
            std::process::id(),
            n
        ))
    }

    #[test]
    fn guard_rejects_source_equal_to_library_root() {
        let dir = unique_dir("eq");
        fs::create_dir_all(&dir).unwrap();
        let result = guard_against_self_import(&dir, &dir);
        assert!(result.is_err(), "source == root must be refused");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_rejects_source_inside_library_root() {
        let root = unique_dir("inside-root");
        let inner = root.join("subdir");
        fs::create_dir_all(&inner).unwrap();
        let result = guard_against_self_import(&inner, &root);
        assert!(result.is_err(), "source nested under root must be refused");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn guard_rejects_source_containing_library_root() {
        let outer = unique_dir("contains");
        let root = outer.join("library");
        fs::create_dir_all(&root).unwrap();
        let result = guard_against_self_import(&outer, &root);
        assert!(
            result.is_err(),
            "source containing the library must be refused"
        );
        let _ = fs::remove_dir_all(&outer);
    }

    #[test]
    fn guard_accepts_disjoint_paths() {
        let a = unique_dir("disjoint-a");
        let b = unique_dir("disjoint-b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let result = guard_against_self_import(&a, &b);
        assert!(result.is_ok(), "unrelated source and root must pass: {result:?}");
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    // Build only the fields needed to describe an SD source for the guard tests.
    fn sd_source(path: &Path) -> ImportSource {
        ImportSource {
            path: path.to_string_lossy().into_owned(),
            label: "test-sd".into(),
            read_only: false,
            file_count: 1,
            total_bytes: 4,
            detected_kind: None,
            marks_events: false,
        }
    }

    #[test]
    fn events_only_is_refused_for_a_camera_that_does_not_mark_events() {
        use crate::scan::naming::CameraKind;
        let card = |kind| ImportSource { detected_kind: kind, ..sd_source(Path::new("/card")) };
        let wolf = card(Some(CameraKind::WolfBox));
        assert!(guard_events_only(std::slice::from_ref(&wolf)).is_ok());
        assert!(guard_events_only(&[wolf.clone(), card(Some(CameraKind::Miltona))]).is_err());
        assert!(guard_events_only(&[wolf, card(None)]).is_err());
    }

    #[test]
    fn deletes_only_from_a_card_when_chosen_and_everything_is_safe() {
        let delete = ImportKind::Card { delete: true, events_only: false };
        let card = sd_source(Path::new("/card"));
        let read_only = ImportSource { read_only: true, ..card.clone() };
        let entry = |verified| types::FileEntry {
            rel_path: "a.MP4".into(),
            size: 4,
            source_hash: [0; 32],
            staged_path: PathBuf::new(),
            verified,
        };
        let good = [entry(true)];
        let bad = ["b.MP4: Input/output error".to_string()];

        assert!(may_delete(delete, &card, &good, &[], true, false));

        let keep = ImportKind::Card { delete: false, events_only: true };
        assert!(!may_delete(keep, &card, &good, &[], true, false));
        assert!(!may_delete(ImportKind::Folder, &card, &good, &[], true, false));
        assert!(!may_delete(delete, &read_only, &good, &[], true, false));
        assert!(!may_delete(delete, &card, &[entry(true), entry(false)], &[], true, false));
        assert!(!may_delete(delete, &card, &good, &bad, true, false));
        assert!(!may_delete(delete, &card, &good, &[], false, false));
        assert!(!may_delete(delete, &card, &good, &[], true, true));
    }

    #[test]
    fn sd_guard_rejects_every_kind_of_overlap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("library");
        let inner = root.join("Normal");
        fs::create_dir_all(root.join("Videos")).unwrap();
        fs::create_dir_all(&inner).unwrap();
        let clip = inner.join("clip.mp4");
        fs::write(&clip, b"clip").unwrap();

        // Users may open either the library itself or its Videos subfolder.
        for opened in [root.clone(), root.join("Videos")] {
            // The source may be the library, a folder inside it, or its parent.
            for source in [root.as_path(), inner.as_path(), tmp.path()] {
                let e = guard_sd_sources(&opened.to_string_lossy(), &[sd_source(source)])
                    .expect_err(&format!("must refuse {source:?} for {opened:?}"));
                // The message says which of the two is inside the other.
                assert_eq!(matches!(e, AppError::CardInLibrary { .. }), source == inner, "{e}");
            }
        }
        // Rejecting the import is read-only: the library's footage stays put.
        assert_eq!(fs::read(&clip).unwrap(), b"clip");
    }

    #[test]
    fn sd_guard_checks_all_sources_and_accepts_separate_cards() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("library");
        let card = tmp.path().join("card");
        // A shared name prefix is not a shared directory.
        let sibling = tmp.path().join("library-card");
        for dir in [&root, &card, &sibling] {
            fs::create_dir_all(dir).unwrap();
        }
        let root_str = root.to_string_lossy();

        // Separate removable cards must remain importable, including several at once.
        assert!(guard_sd_sources(&root_str, &[sd_source(&card), sd_source(&sibling)]).is_ok());
        // A safe first card must not hide an unsafe later one.
        let mut on_library = sd_source(&root);
        on_library.label = "second-card".into();
        let e = guard_sd_sources(&root_str, &[sd_source(&card), on_library]).unwrap_err();
        // The message says which card it is.
        assert!(e.to_string().contains("second-card"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn sd_guard_rejects_symlink_to_library() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("library");
        let link = tmp.path().join("card-link");
        fs::create_dir_all(&root).unwrap();
        // Different path strings can still refer to the same directory.
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(guard_sd_sources(&root.to_string_lossy(), &[sd_source(&link)]).is_err());
    }

    #[test]
    fn resolve_library_root_strips_videos_suffix() {
        let parent = unique_dir("rootres");
        let videos = parent.join("Videos");
        fs::create_dir_all(&videos).unwrap();

        let resolved = resolve_library_root(&videos.to_string_lossy());
        // Parent is the resolved root.
        assert_eq!(resolved, parent);

        // A path that doesn't end in /Videos is left alone.
        let plain = resolve_library_root(&parent.to_string_lossy());
        assert_eq!(plain, parent);

        let _ = fs::remove_dir_all(&parent);
    }
}
