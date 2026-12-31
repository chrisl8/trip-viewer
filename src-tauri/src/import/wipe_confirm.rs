use crate::error::AppError;
use crate::import::types::{ImportSource, SourceResult};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Manager};

/// A request to delete the verified imported files from one SD card.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WipeConfirmRequest {
    /// Prevents a delayed answer from approving deletion on another card.
    pub id: u64,
    pub source_label: String,
    pub source_path: String,
    pub files_staged: u32,
    pub bytes_staged: u64,
}

#[derive(Default)]
struct PromptState {
    next_id: u64,
    pending: Option<(WipeConfirmRequest, mpsc::Sender<bool>)>,
}

/// Stores the confirmation currently waiting for the user.
#[derive(Default)]
pub(crate) struct WipeConfirmations {
    state: Mutex<PromptState>,
}

impl WipeConfirmations {
    /// Recover the current request when the frontend mounts or reloads.
    pub(crate) fn pending(&self) -> Result<Option<WipeConfirmRequest>, AppError> {
        let state = self.state.lock().map_err(|_| lock_error())?;
        Ok(state.pending.as_ref().map(|(request, _)| request.clone()))
    }

    /// Accept one answer only for the card and request currently displayed.
    pub(crate) fn resolve(&self, id: u64, delete: bool) -> Result<(), AppError> {
        let mut state = self.state.lock().map_err(|_| lock_error())?;
        // A repeated or stale answer must never approve a different card.
        if state.pending.as_ref().map(|(request, _)| request.id) != Some(id) {
            return Err(AppError::Internal(
                "This SD card confirmation is no longer active.".into(),
            ));
        }
        let (_, sender) = state
            .pending
            .take()
            .expect("matching confirmation is present");
        sender.send(delete).map_err(|_| AppError::NoImportRunning)
    }

    /// Wait for an explicit decision. Only `true` permits deleting files.
    fn ask(
        &self,
        source: &ImportSource,
        copied: (u32, u64),
        cancel_flag: &AtomicBool,
        emit: impl FnOnce(&WipeConfirmRequest) -> bool,
        window_open: impl Fn() -> bool,
    ) -> bool {
        // Don't ask, and don't delete, if the import was cancelled or nobody can answer.
        if cancel_flag.load(Ordering::Relaxed) || !window_open() {
            return false;
        }
        let (sender, receiver) = mpsc::channel();
        let request = {
            let Ok(mut state) = self.state.lock() else {
                return false;
            };
            // Preserve an unexpected existing request rather than overwriting it.
            if state.pending.is_some() {
                return false;
            }
            state.next_id += 1;
            let request = WipeConfirmRequest {
                id: state.next_id,
                source_label: source.label.clone(),
                source_path: source.path.clone(),
                files_staged: copied.0,
                bytes_staged: copied.1,
            };
            // Register before emitting so an immediate answer has somewhere to go.
            state.pending = Some((request.clone(), sender));
            request
        };

        let delete = if emit(&request) {
            loop {
                match receiver.recv_timeout(Duration::from_millis(200)) {
                    Ok(delete) => break delete,
                    // Release the worker if the import is cancelled or the window closes.
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if cancel_flag.load(Ordering::Relaxed) || !window_open() {
                            break false;
                        }
                    }
                    // Losing the response channel keeps the originals on the card.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break false,
                }
            }
        } else {
            // The user couldn't see the question, so deletion isn't approved.
            false
        };

        // Remove this request even if the lock was poisoned, preventing stale dialogs.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.pending.as_ref().map(|(pending, _)| pending.id) == Some(request.id) {
            state.pending = None;
        }
        // Cancellation takes priority even if the user also clicked Delete.
        delete && !cancel_flag.load(Ordering::Relaxed)
    }
}

/// Report an unavailable confirmation state to the frontend.
fn lock_error() -> AppError {
    AppError::Internal("SD card confirmation state is unavailable.".into())
}

/// Call the existing wipe only after the user explicitly approves it.
/// The caller invokes this only when all existing wipe safety checks passed.
pub(crate) fn wipe_after_confirmation(
    app: &tauri::AppHandle,
    source: &ImportSource,
    result: &SourceResult,
    cancel_flag: &AtomicBool,
    wipe: impl FnOnce() -> Result<u32, AppError>,
) -> Option<Result<u32, AppError>> {
    let state = app.state::<super::ImportState>();
    run_if_confirmed(
        || {
            state.wipe_confirmations.ask(
                source,
                // Report the actual number and size of files that were verified.
                (result.files_staged, result.bytes_staged),
                cancel_flag,
                |request| app.emit("import:confirmWipe", request).is_ok(),
                // Only the main window displays the confirmation dialog.
                || app.get_webview_window("main").is_some(),
            )
        },
        cancel_flag,
        wipe,
    )
}

/// Separate the decision gate from Tauri so tests can verify that declining
/// never invokes the deletion operation.
fn run_if_confirmed<T>(
    confirm: impl FnOnce() -> bool,
    cancel_flag: &AtomicBool,
    wipe: impl FnOnce() -> T,
) -> Option<T> {
    if confirm() && !cancel_flag.load(Ordering::Relaxed) {
        Some(wipe())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> ImportSource {
        ImportSource {
            path: "/card".into(),
            label: "SD card".into(),
            read_only: false,
            file_count: 2,
            total_bytes: 8,
            detected_kind: None,
        }
    }

    #[test]
    fn only_explicit_approval_runs_the_wipe() {
        // Exercise the same decision gate used by the import pipeline.
        for delete in [false, true] {
            let prompts = WipeConfirmations::default();
            let cancel = AtomicBool::new(false);
            let mut wiped = false;
            let result = run_if_confirmed(
                || {
                    prompts.ask(
                        &source(),
                        (2, 8),
                        &cancel,
                        |request| {
                            assert_eq!(request.source_path, "/card");
                            assert_eq!((request.files_staged, request.bytes_staged), (2, 8));
                            assert_eq!(prompts.pending().unwrap().unwrap().id, request.id);
                            prompts.resolve(request.id, delete).unwrap();
                            true
                        },
                        || true,
                    )
                },
                &cancel,
                || {
                    wiped = true;
                },
            );
            assert_eq!(wiped, delete);
            assert_eq!(result.is_some(), delete);
            assert!(prompts.pending().unwrap().is_none());
        }
    }

    #[test]
    fn unavailable_ui_keeps_files_and_clears_the_prompt() {
        let prompts = WipeConfirmations::default();
        let cancel = AtomicBool::new(false);

        // A failed event must never be interpreted as approval.
        assert!(!prompts.ask(&source(), (1, 4), &cancel, |_| false, || true));
        assert!(prompts.pending().unwrap().is_none());

        // Closing the window before or during the question keeps the files.
        assert!(!prompts.ask(
            &source(),
            (1, 4),
            &cancel,
            |_| panic!("no window"),
            || false
        ));
        let open = std::cell::Cell::new(true);
        assert!(!prompts.ask(
            &source(),
            (1, 4),
            &cancel,
            |_| {
                open.set(false);
                true
            },
            || open.get()
        ));
        assert!(prompts.pending().unwrap().is_none());
    }

    #[test]
    fn cancelled_import_never_deletes_even_after_approval() {
        let prompts = WipeConfirmations::default();
        let cancel = AtomicBool::new(true);
        assert!(!prompts.ask(&source(), (1, 4), &cancel, |_| panic!("cancelled"), || true));

        cancel.store(false, Ordering::Relaxed);
        assert!(!prompts.ask(
            &source(),
            (1, 4),
            &cancel,
            |_| {
                cancel.store(true, Ordering::Relaxed);
                true
            },
            || true
        ));
        assert!(prompts.pending().unwrap().is_none());

        cancel.store(false, Ordering::Relaxed);
        let result: Option<()> = run_if_confirmed(
            || {
                prompts.ask(
                    &source(),
                    (1, 4),
                    &cancel,
                    |request| {
                        prompts.resolve(request.id, true).unwrap();
                        cancel.store(true, Ordering::Relaxed);
                        true
                    },
                    || true,
                )
            },
            &cancel,
            || panic!("a cancelled import must not delete files"),
        );
        assert!(result.is_none());
    }

    #[test]
    fn stale_answers_cannot_approve_another_card() {
        let prompts = WipeConfirmations::default();
        let cancel = AtomicBool::new(false);
        assert!(prompts.resolve(1, true).is_err());
        let mut first = 0;
        assert!(!prompts.ask(
            &source(),
            (1, 4),
            &cancel,
            |request| {
                first = request.id;
                prompts.resolve(request.id, false).unwrap();
                true
            },
            || true
        ));

        // A late Delete from the previous card is rejected by the next card.
        assert!(!prompts.ask(
            &source(),
            (1, 4),
            &cancel,
            |request| {
                assert_ne!(first, request.id);
                assert!(prompts.resolve(first, true).is_err());
                assert_eq!(prompts.pending().unwrap().unwrap().id, request.id);
                prompts.resolve(request.id, false).unwrap();
                assert!(prompts.resolve(request.id, true).is_err());
                true
            },
            || true
        ));
    }

    #[test]
    fn request_uses_the_frontend_field_names() {
        // Keep the serialized event compatible with the TypeScript definition.
        let prompts = WipeConfirmations::default();
        prompts.ask(
            &source(),
            (2, 8),
            &AtomicBool::new(false),
            |request| {
                assert_eq!(
                    serde_json::to_value(request).unwrap(),
                    serde_json::json!({
                        "id": 1,
                        "sourceLabel": "SD card",
                        "sourcePath": "/card",
                        "filesStaged": 2,
                        "bytesStaged": 8
                    })
                );
                false
            },
            || true,
        );
    }
}
