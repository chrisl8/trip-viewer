use crate::error::AppError;
use crate::import::logger::ImportLogger;
use crate::import::types::{FileEntry, ImportPhase, ImportProgress, ImportSource};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tauri::Emitter;

/// Minimum interval between progress events (66ms ≈ 15 updates/sec).
const PROGRESS_THROTTLE_MS: u128 = 66;

/// Free up the card by deleting the files that were just imported.
///
/// Folders, settings and the camera's own files stay, so the camera doesn't
/// have to set the card up again. Only called when every file was verified
/// and the source is not read-only. Returns how many files couldn't be
/// deleted.
pub(crate) fn wipe_source(
    source: &ImportSource,
    manifest: &[FileEntry],
    cancel_flag: &AtomicBool,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> Result<u32, AppError> {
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
    let failed = delete_imported(
        Path::new(&source.path),
        manifest,
        cancel_flag,
        logger,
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
    Ok(failed)
}

/// Delete exactly the files in `manifest` from `source_path`. A file that
/// wasn't verified, or whose size changed since it was copied, is kept.
fn delete_imported(
    source_path: &Path,
    manifest: &[FileEntry],
    cancel_flag: &AtomicBool,
    logger: &mut ImportLogger,
    mut on_progress: impl FnMut(u32, &str),
) -> Result<u32, AppError> {
    let mut failed = 0u32;
    for (i, entry) in manifest.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let path = source_path.join(&entry.rel_path);
        let unchanged = fs::symlink_metadata(&path)
            .is_ok_and(|m| m.is_file() && m.len() == entry.size);
        if !entry.verified || !unchanged {
            failed += 1;
            logger.warn(&format!(
                "Kept {}: it is missing, or not the file that was copied",
                path.display()
            ));
        } else if let Err(e) = fs::remove_file(&path) {
            failed += 1;
            logger.warn(&format!("Failed to delete file {}: {e}", path.display()));
        } else {
            logger.info(&format!("Deleted file: {}", path.display()));
        }
        on_progress((i + 1) as u32, &entry.rel_path);
    }
    Ok(failed)
}

// Test helper verifies event filtering against the actual deletion operation.
#[cfg(test)]
pub(super) fn delete_for_event_tests(
    source: &Path,
    manifest: &[FileEntry],
    logger: &mut ImportLogger,
) -> u32 {
    delete_imported(source, manifest, &AtomicBool::new(false), logger, |_, _| {}).unwrap()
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
}
