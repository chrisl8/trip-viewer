use crate::error::AppError;
use crate::import::logger::ImportLogger;
use crate::import::types::{FileEntry, ImportPhase, ImportProgress, ImportSource};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

/// Minimum interval between progress events (66ms ≈ 15 updates/sec).
const PROGRESS_THROTTLE_MS: u128 = 66;

/// Free up the card by deleting the files that were just imported.
///
/// Folders, settings and the camera's own files stay, so the camera doesn't
/// have to set the card up again. Only called when every file was verified
/// and the source is not read-only. Returns how many files couldn't be
/// deleted, and whether the wipe was stopped by the user or because the UI was unavailable.
pub(crate) fn wipe_source(
    source: &ImportSource,
    manifest: &[FileEntry],
    cancel_flag: &AtomicBool,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> Result<(u32, bool), AppError> {
    logger.info(&format!(
        "Phase 3: Removing imported files from {} ({})",
        source.label, source.path
    ));
    let _ = app.emit("import:phase", super::types::ImportPhaseChange {
        phase: ImportPhase::Wiping,
        source_label: source.label.clone(),
        message: format!("Removing imported files from {}", source.label),
    });

    let total = manifest.len() as u32;
    let mut last_emit = Instant::now();
    let (failed, stopped) = delete_imported_with(
        Path::new(&source.path),
        manifest,
        cancel_flag,
        logger,
        |path, error| {
            // Use managed state so the prompt doesn't add another channel to
            // every stage of the import pipeline.
            let state = app.state::<super::ImportState>();
            state.wipe_prompts.ask(
                &source.label,
                path,
                error,
                cancel_flag,
                // If the event can't reach the UI, the prompt defaults to cancelling.
                |prompt| app.emit("import:wipeError", prompt).is_ok(),
                // Stop waiting if no window remains that could answer the dialog.
                || app.get_webview_window("main").is_some(),
            )
        },
        |done, file| {
            if done != total && last_emit.elapsed().as_millis() < PROGRESS_THROTTLE_MS {
                return;
            }
            last_emit = Instant::now();
            let _ = app.emit("import:progress", ImportProgress {
                phase: ImportPhase::Wiping,
                source_label: source.label.clone(),
                files_done: done,
                files_total: total,
                bytes_done: 0,
                bytes_total: 0,
                current_file: file.to_string(),
                speed_bps: 0.0,
            });
        },
    )?;

    logger.info(&format!(
        "Removed {} imported files from {}",
        total - failed,
        source.label
    ));
    Ok((failed, stopped))
}

/// The user's answer when an imported file can't be deleted from the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WipeErrorAction {
    /// Try deleting the same file again after checking it hasn't changed.
    Retry,
    /// Keep this file on the card and continue with the remaining files.
    Skip,
    /// Keep this and all remaining files on this card; still save copied files.
    Cancel,
}

/// Details sent to the UI for one failed deletion.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WipeError {
    /// Identifies this prompt so a late or repeated answer can't affect another file.
    pub id: u64,
    pub path: String,
    pub error: String,
    pub source_label: String,
}

#[derive(Default)]
struct PromptState {
    next_id: u64,
    pending: Option<(WipeError, mpsc::Sender<WipeErrorAction>)>,
}

/// Holds at most one pending deletion prompt. Import operations themselves
/// are serialized by `ImportState::running`.
#[derive(Default)]
pub(crate) struct WipePrompts {
    state: Mutex<PromptState>,
}

impl WipePrompts {
    /// Return the pending prompt so a remounted UI can display it again.
    pub(crate) fn pending(&self) -> Result<Option<WipeError>, AppError> {
        let state = self.state.lock().map_err(|_| prompt_lock_error())?;
        Ok(state.pending.as_ref().map(|(prompt, _)| prompt.clone()))
    }

    /// Deliver an answer only to the prompt that requested it.
    pub(crate) fn resolve(&self, id: u64, action: WipeErrorAction) -> Result<(), AppError> {
        let mut state = self.state.lock().map_err(|_| prompt_lock_error())?;
        // Reject stale answers rather than applying them to a different file.
        if state.pending.as_ref().map(|(prompt, _)| prompt.id) != Some(id) {
            return Err(AppError::Internal(
                "This SD card deletion prompt is no longer active.".into(),
            ));
        }
        let (_, sender) = state.pending.take().expect("matching prompt is present");
        sender.send(action).map_err(|_| AppError::NoImportRunning)
    }

    fn clear(&self, id: u64) {
        // Also clear a poisoned lock's entry so the UI can't keep showing an
        // unanswered prompt after the worker has stopped waiting.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.pending.as_ref().map(|(prompt, _)| prompt.id) == Some(id) {
            state.pending = None;
        }
    }

    fn ask(
        &self,
        source_label: &str,
        path: &Path,
        error: &io::Error,
        cancel_flag: &AtomicBool,
        emit: impl FnOnce(&WipeError) -> bool,
        window_open: impl Fn() -> bool,
    ) -> WipeErrorAction {
        let (sender, receiver) = mpsc::channel();
        let prompt = {
            let Ok(mut state) = self.state.lock() else {
                // Without a working prompt, keep the remaining files.
                return WipeErrorAction::Cancel;
            };
            state.next_id += 1;
            let prompt = WipeError {
                id: state.next_id,
                path: path.to_string_lossy().into_owned(),
                error: error.to_string(),
                source_label: source_label.to_string(),
            };
            // Store the prompt before emitting so an immediate answer finds it.
            state.pending = Some((prompt.clone(), sender));
            prompt
        };

        let action = if !emit(&prompt) {
            // Never assume deletion is allowed when the user couldn't be asked.
            WipeErrorAction::Cancel
        } else {
            loop {
                match receiver.recv_timeout(Duration::from_millis(200)) {
                    Ok(action) => break action,
                    // Wake periodically to notice cancellation or a closed window.
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if cancel_flag.load(Ordering::Relaxed) || !window_open() {
                            break WipeErrorAction::Cancel;
                        }
                    }
                    // A disconnected channel also stops deleting files.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break WipeErrorAction::Cancel,
                }
            }
        };
        self.clear(prompt.id);
        action
    }
}

/// Convert a poisoned prompt lock into an error returned to the UI.
fn prompt_lock_error() -> AppError {
    AppError::Internal("SD card deletion prompt state is unavailable.".into())
}

/// Original deletion behavior, kept for the existing tests: report a failed
/// deletion and continue with the next file.
#[cfg(test)]
fn delete_imported(
    source_path: &Path,
    manifest: &[FileEntry],
    cancel_flag: &AtomicBool,
    logger: &mut ImportLogger,
    on_progress: impl FnMut(u32, &str),
) -> Result<u32, AppError> {
    // Existing tests verify which files are eligible, independent of prompts.
    delete_imported_with(
        source_path,
        manifest,
        cancel_flag,
        logger,
        |_, _| WipeErrorAction::Skip,
        on_progress,
    )
    .map(|(failed, _)| failed)
}

/// Check that the path still refers to a regular file of the copied size.
/// Used for the first attempt and again before every retry.
fn is_unchanged(path: &Path, entry: &FileEntry) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == entry.size)
}

/// Delete exactly the files in `manifest` from `source_path`. A file that
/// wasn't verified, or whose size changed since it was copied, is kept.
/// Returns the number of files kept and whether the user stopped this wipe.
fn delete_imported_with(
    source_path: &Path,
    manifest: &[FileEntry],
    cancel_flag: &AtomicBool,
    logger: &mut ImportLogger,
    on_error: impl FnMut(&Path, &io::Error) -> WipeErrorAction,
    on_progress: impl FnMut(u32, &str),
) -> Result<(u32, bool), AppError> {
    // Production deletion uses the filesystem directly; tests can substitute
    // a failing operation to exercise decisions on every platform.
    delete_imported_using(
        source_path,
        manifest,
        cancel_flag,
        logger,
        |p| fs::remove_file(p),
        on_error,
        on_progress,
    )
}

/// Shared deletion loop with an injectable removal operation for testing.
#[allow(clippy::too_many_arguments)] // Keeps the deletion and decision callbacks explicit for tests.
fn delete_imported_using(
    source_path: &Path,
    manifest: &[FileEntry],
    cancel_flag: &AtomicBool,
    logger: &mut ImportLogger,
    mut remove: impl FnMut(&Path) -> io::Result<()>,
    mut on_error: impl FnMut(&Path, &io::Error) -> WipeErrorAction,
    mut on_progress: impl FnMut(u32, &str),
) -> Result<(u32, bool), AppError> {
    let mut failed = 0u32;
    for (i, entry) in manifest.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let path = source_path.join(&entry.rel_path);
        if !entry.verified || !is_unchanged(&path, entry) {
            failed += 1;
            logger.warn(&format!(
                "Kept {}: it is missing, or not the file that was copied",
                path.display()
            ));
        } else {
            let mut removed = remove(&path);
            loop {
                match removed {
                    Ok(()) => {
                        logger.info(&format!("Deleted file: {}", path.display()));
                        break;
                    }
                    Err(e) => {
                        logger.warn(&format!("Failed to delete file {}: {e}", path.display()));
                        // Let the user decide, for example after closing a
                        // program that had locked the file.
                        let action = on_error(&path, &e);
                        if cancel_flag.load(Ordering::Relaxed) {
                            // Cancelling the whole import takes priority over a retry.
                            return Err(AppError::Internal("interrupted by user".into()));
                        }
                        match action {
                            WipeErrorAction::Retry => {
                                // The file may have changed while the dialog was open.
                                // Never delete it unless it still passes the initial check.
                                if !is_unchanged(&path, entry) {
                                    failed += 1;
                                    logger.warn(&format!(
                                        "Kept {}: it is missing, or not the file that was copied",
                                        path.display()
                                    ));
                                    break;
                                }
                                removed = remove(&path);
                            }
                            WipeErrorAction::Skip => {
                                failed += 1;
                                logger.warn(&format!("Left on card: {}", path.display()));
                                break;
                            }
                            WipeErrorAction::Cancel => {
                                // Count the current and remaining files as kept.
                                // Return normally so the pipeline still moves the
                                // verified copies into the library.
                                failed += (manifest.len() - i) as u32;
                                logger.warn(&format!(
                                    "Stopped removing files from the card; kept {}",
                                    path.display()
                                ));
                                return Ok((failed, true));
                            }
                        }
                    }
                }
            }
        }
        on_progress((i + 1) as u32, &entry.rel_path);
    }
    Ok((failed, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(rel_path: &str, size: u64, verified: bool) -> FileEntry {
        FileEntry {
            rel_path: rel_path.into(),
            size,
            source_hash: [0u8; 32],
            staged_path: std::path::PathBuf::new(),
            verified,
        }
    }

    fn card(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for f in files {
            let path = dir.path().join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"data").unwrap();
        }
        dir
    }

    fn delete(card: &Path, manifest: &[FileEntry], cancel: bool) -> Result<u32, AppError> {
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();
        delete_imported(card, manifest, &AtomicBool::new(cancel), &mut logger, |_, _| {})
    }

    #[test]
    fn only_imported_files_are_deleted() {
        let kept = [
            "front_photo/.PreAllocFile_1",
            "GPS_Player.txt",
            "SETTING/user.cfg",
            "device.uid",
            "front_norm/recorded_after_copying.MP4",
        ];
        let card = card(&[&kept[..], &["front_norm/a.MP4", "rear_norm/b.MP4"]].concat());
        let manifest = [entry("front_norm/a.MP4", 4, true), entry("rear_norm/b.MP4", 4, true)];

        assert_eq!(delete(card.path(), &manifest, false).unwrap(), 0);
        assert!(!card.path().join("front_norm/a.MP4").exists());
        assert!(!card.path().join("rear_norm/b.MP4").exists());
        assert!(card.path().join("rear_norm").is_dir(), "empty folders stay");
        for f in kept {
            assert!(card.path().join(f).exists(), "{f} must stay");
        }
    }

    #[test]
    fn unverified_or_changed_files_are_kept_and_reported() {
        let card = card(&["unverified.MP4", "grew.MP4"]);
        let manifest = [
            entry("unverified.MP4", 4, false),
            entry("grew.MP4", 3, true),
            entry("gone.MP4", 4, true),
        ];
        assert_eq!(delete(card.path(), &manifest, false).unwrap(), 3);
        assert!(card.path().join("unverified.MP4").exists());
        assert!(card.path().join("grew.MP4").exists());
    }

    #[test]
    fn cancelling_deletes_nothing_more() {
        let card = card(&["a.MP4"]);
        assert!(delete(card.path(), &[entry("a.MP4", 4, true)], true).is_err());
        assert!(card.path().join("a.MP4").exists());
    }
    // Run deletion with a temporary logger, injecting failures without relying
    // on operating-system permissions or running as a non-root user.
    fn run_decisions(
        card: &Path,
        manifest: &[FileEntry],
        cancel: &AtomicBool,
        remove: impl FnMut(&Path) -> io::Result<()>,
        decide: impl FnMut(&Path, &io::Error) -> WipeErrorAction,
    ) -> Result<(u32, bool), AppError> {
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();
        delete_imported_using(
            card,
            manifest,
            cancel,
            &mut logger,
            remove,
            decide,
            |_, _| {},
        )
    }

    fn locked() -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, "file is locked")
    }

    #[test]
    fn retry_repeats_prompt_until_deletion_succeeds() {
        let card = card(&["a.MP4"]);
        let mut attempts = 0;
        let mut prompts = 0;
        let result = run_decisions(
            card.path(),
            &[entry("a.MP4", 4, true)],
            &AtomicBool::new(false),
            |p| {
                attempts += 1;
                if attempts < 3 {
                    Err(locked())
                } else {
                    fs::remove_file(p)
                }
            },
            |path, error| {
                prompts += 1;
                assert_eq!(path, card.path().join("a.MP4"));
                assert_eq!(error.to_string(), "file is locked");
                WipeErrorAction::Retry
            },
        )
        .unwrap();
        assert_eq!(result, (0, false));
        assert_eq!((attempts, prompts), (3, 2));
        assert!(!card.path().join("a.MP4").exists());
    }

    #[test]
    fn skip_keeps_one_file_and_continues() {
        let card = card(&["a.MP4", "b.MP4"]);
        let result = run_decisions(
            card.path(),
            &[entry("a.MP4", 4, true), entry("b.MP4", 4, true)],
            &AtomicBool::new(false),
            |p| {
                if p.ends_with("a.MP4") {
                    Err(locked())
                } else {
                    fs::remove_file(p)
                }
            },
            |_, _| WipeErrorAction::Skip,
        )
        .unwrap();
        assert_eq!(result, (1, false));
        assert!(card.path().join("a.MP4").exists());
        assert!(!card.path().join("b.MP4").exists());
    }

    #[test]
    fn cancel_wipe_keeps_current_and_remaining_files() {
        let card = card(&["a.MP4", "b.MP4", "c.MP4"]);
        let result = run_decisions(
            card.path(),
            &[
                entry("a.MP4", 4, true),
                entry("b.MP4", 4, true),
                entry("c.MP4", 4, true),
            ],
            &AtomicBool::new(false),
            |p| {
                if p.ends_with("b.MP4") {
                    Err(locked())
                } else {
                    fs::remove_file(p)
                }
            },
            |_, _| WipeErrorAction::Cancel,
        )
        .unwrap();
        // Returning success lets the pipeline continue distributing verified copies.
        assert_eq!(result, (2, true));
        assert!(!card.path().join("a.MP4").exists());
        assert!(card.path().join("b.MP4").exists());
        assert!(card.path().join("c.MP4").exists());
    }

    #[test]
    fn retry_keeps_a_file_that_changed_while_waiting() {
        let card = card(&["a.MP4"]);
        let mut attempts = 0;
        let result = run_decisions(
            card.path(),
            &[entry("a.MP4", 4, true)],
            &AtomicBool::new(false),
            |p| {
                attempts += 1;
                if attempts == 1 {
                    Err(locked())
                } else {
                    fs::remove_file(p)
                }
            },
            |p, _| {
                // Simulate a new recording replacing the file during the prompt.
                fs::write(p, b"new recording").unwrap();
                WipeErrorAction::Retry
            },
        )
        .unwrap();
        assert_eq!(result, (1, false));
        assert_eq!(attempts, 1);
        assert_eq!(
            fs::read(card.path().join("a.MP4")).unwrap(),
            b"new recording"
        );
    }

    #[test]
    fn ineligible_files_are_kept_without_prompting() {
        let card = card(&["unverified.MP4", "changed.MP4"]);
        let result = run_decisions(
            card.path(),
            &[
                entry("unverified.MP4", 4, false),
                entry("changed.MP4", 3, true),
                entry("missing.MP4", 4, true),
            ],
            &AtomicBool::new(false),
            |_| panic!("ineligible files must not be deleted"),
            |_, _| panic!("ineligible files must not offer a retry"),
        )
        .unwrap();
        assert_eq!(result, (3, false));
    }

    #[test]
    fn whole_import_cancellation_overrides_retry() {
        let card = card(&["a.MP4"]);
        let cancel = AtomicBool::new(false);
        let mut attempts = 0;
        let result = run_decisions(
            card.path(),
            &[entry("a.MP4", 4, true)],
            &cancel,
            |p| {
                attempts += 1;
                if attempts == 1 {
                    Err(locked())
                } else {
                    fs::remove_file(p)
                }
            },
            |_, _| {
                cancel.store(true, Ordering::Relaxed);
                WipeErrorAction::Retry
            },
        );
        assert!(result.is_err());
        assert_eq!(attempts, 1);
        assert!(card.path().join("a.MP4").exists());
    }

    #[test]
    fn prompts_deliver_only_matching_answers() {
        let prompts = WipePrompts::default();
        let cancel = AtomicBool::new(false);
        let mut previous = 0;
        for action in [
            WipeErrorAction::Retry,
            WipeErrorAction::Skip,
            WipeErrorAction::Cancel,
        ] {
            let result = prompts.ask(
                "SD card",
                Path::new("/card/a.MP4"),
                &locked(),
                &cancel,
                |p| {
                    assert_ne!(p.id, previous);
                    assert_eq!(p.source_label, "SD card");
                    assert_eq!(prompts.pending().unwrap().unwrap().id, p.id);
                    if previous != 0 {
                        // A repeated answer to the previous prompt must be rejected.
                        assert!(prompts.resolve(previous, WipeErrorAction::Retry).is_err());
                    }
                    previous = p.id;
                    // An immediate answer must work as soon as the event is emitted.
                    prompts.resolve(p.id, action).unwrap();
                    true
                },
                || true,
            );
            assert_eq!(result, action);
            assert!(prompts.pending().unwrap().is_none());
            assert!(prompts.resolve(previous, action).is_err());
        }
    }

    #[test]
    fn unavailable_ui_or_cancelled_import_stops_waiting_safely() {
        let prompts = WipePrompts::default();
        let cancel = AtomicBool::new(false);
        let error = locked();
        let path = Path::new("/card/a.MP4");

        // Failure to emit the event must not retry deletion.
        assert_eq!(
            prompts.ask("SD card", path, &error, &cancel, |_| false, || true),
            WipeErrorAction::Cancel
        );
        assert!(prompts.pending().unwrap().is_none());

        // Closing the main window stops the remaining wipe.
        assert_eq!(
            prompts.ask("SD card", path, &error, &cancel, |_| true, || false),
            WipeErrorAction::Cancel
        );
        assert!(prompts.pending().unwrap().is_none());

        // Cancelling the entire import also releases a waiting prompt.
        assert_eq!(
            prompts.ask(
                "SD card",
                path,
                &error,
                &cancel,
                |_| {
                    cancel.store(true, Ordering::Relaxed);
                    true
                },
                || true
            ),
            WipeErrorAction::Cancel
        );
        assert!(prompts.pending().unwrap().is_none());
    }

    #[test]
    fn prompt_serializes_to_the_frontend_format() {
        // Check the wire names shared with the TypeScript IPC definitions.
        let prompt = WipeError {
            id: 1,
            path: "/card/a.MP4".into(),
            error: "locked".into(),
            source_label: "SD card".into(),
        };
        assert_eq!(
            serde_json::to_value(prompt).unwrap(),
            serde_json::json!({
                "id": 1, "path": "/card/a.MP4", "error": "locked", "sourceLabel": "SD card"
            })
        );
        for (name, action) in [
            ("retry", WipeErrorAction::Retry),
            ("skip", WipeErrorAction::Skip),
            ("cancel", WipeErrorAction::Cancel),
        ] {
            assert_eq!(
                serde_json::from_value::<WipeErrorAction>(serde_json::json!(name)).unwrap(),
                action
            );
        }
        assert!(serde_json::from_value::<WipeErrorAction>(serde_json::json!("unknown")).is_err());
    }
}
