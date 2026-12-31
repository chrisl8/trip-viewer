use crate::avi;
use crate::avi_originals::AVI_FOLDER;
use crate::error::AppError;
use crate::import::config::ImportConfig;
use crate::import::hasher;
use crate::import::logger::ImportLogger;
use crate::import::types::{
    DistributeResult, FileEntry, ImportPhase, ImportProgress, ImportWarning, UnknownFile,
    UnknownFileAction, UnknownFileDecision,
};
use crate::scan::naming;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;

/// Distribute staged files to Videos/ and Photos/. Collect unknown files.
/// `recovering` is for files that an interrupted import left behind.
pub(crate) fn distribute_files(
    manifest: &[FileEntry],
    root_path: &Path,
    config: &ImportConfig,
    recovering: bool,
    cancel_flag: &AtomicBool,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> Result<(DistributeResult, Vec<UnknownFile>), AppError> {
    if manifest.is_empty() {
        return Ok((
            DistributeResult {
                videos_moved: 0,
                photos_moved: 0,
                dups_skipped: 0,
                avis_kept: 0,
                placed_videos: Vec::new(),
                earliest_date: None,
                latest_date: None,
                warnings: Vec::new(),
            },
            Vec::new(),
        ));
    }

    logger.info("Phase 4: Distributing files");
    let _ = app.emit(
        "import:phase",
        super::types::ImportPhaseChange {
            phase: ImportPhase::Distributing,
            source_label: String::new(),
            message: "Distributing files".to_string(),
        },
    );

    let videos_dir = root_path.join("Videos");
    let photos_dir = root_path.join("Photos");
    fs::create_dir_all(&videos_dir)?;
    fs::create_dir_all(&photos_dir)?;

    let mut result = DistributeResult {
        videos_moved: 0,
        photos_moved: 0,
        dups_skipped: 0,
        avis_kept: 0,
        placed_videos: Vec::new(),
        earliest_date: None,
        latest_date: None,
        warnings: Vec::new(),
    };
    let mut unknowns: Vec<UnknownFile> = Vec::new();
    let mut cut_short: Vec<String> = Vec::new();
    let total = manifest.len() as u32;

    for (i, entry) in manifest.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let filename = Path::new(&entry.rel_path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let ext = Path::new(&filename)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default();

        let _ = app.emit(
            "import:progress",
            ImportProgress {
                phase: ImportPhase::Distributing,
                source_label: String::new(),
                files_done: (i + 1) as u32,
                files_total: total,
                bytes_done: 0,
                bytes_total: 0,
                current_file: filename.clone(),
                speed_bps: 0.0,
            },
        );

        // PreAllocFile — delete
        if filename.starts_with(".PreAllocFile_") {
            let _ = fs::remove_file(&entry.staged_path);
            logger.info(&format!("Deleted PreAllocFile: {filename}"));
            continue;
        }

        // Before the ignored files: someone may once have chosen to ignore every
        // AVI, and these are recordings that may be gone from the card already.
        if let Some(parsed) = naming::parse_avi(&filename) {
            let placed = place_avi(entry, &filename, root_path, recovering)?;
            result.avis_kept += u32::from(placed.kept);
            match placed.mp4 {
                Mp4::Made { path, incomplete } => {
                    logger.info(&format!("Made {} from {filename}", path.display()));
                    if incomplete {
                        logger.warn(&format!("{filename} was cut short or is damaged, so a part is missing from its MP4"));
                        cut_short.push(filename);
                    }
                    result.videos_moved += 1;
                    let day = parsed.start_time.format("%Y-%m-%d").to_string();
                    note_date(&mut result, day);
                }
                Mp4::Known => {
                    logger.info(&format!("Skipped duplicate: {filename}"));
                    result.dups_skipped += 1;
                }
                Mp4::Failed(e) => {
                    let e = match e {
                        AppError::Internal(why) => why,
                        e => e.to_string(),
                    };
                    let msg = format!(
                        "{filename} is safe in the \"{AVI_FOLDER}\" folder, but Trip Viewer couldn't make an MP4 to play. {e}"
                    );
                    logger.warn(&msg);
                    result.warnings.push(msg);
                }
            }
            continue;
        }

        // Ignored file — delete
        if config.is_ignored(&filename) {
            let _ = fs::remove_file(&entry.staged_path);
            logger.info(&format!("Deleted ignored file: {filename}"));
            continue;
        }

        // Classify by extension
        let video_dir = video_destination(&videos_dir, Path::new(&entry.rel_path));
        let dest_dir = match ext.as_str() {
            ".mp4" => Some(video_dir.as_path()),
            ".jpg" | ".jpeg" | ".png" => Some(photos_dir.as_path()),
            _ => None,
        };

        if let Some(dest_dir) = dest_dir {
            fs::create_dir_all(dest_dir)?;
            let moved = move_to_destination(entry, dest_dir, app, logger, &mut result.warnings)?;
            if let Some(dest) = moved {
                match ext.as_str() {
                    ".mp4" => {
                        result.videos_moved += 1;
                        result.placed_videos.push((entry.rel_path.clone(), dest));
                        // Track date range from Wolf Box filename: YYYY_MM_DD_HHMMSS_EE_C.MP4
                        if let Some(date) = extract_date_from_filename(&filename) {
                            note_date(&mut result, date);
                        }
                    }
                    _ => result.photos_moved += 1,
                }
            } else {
                result.dups_skipped += 1;
            }
        } else {
            // Unknown file
            unknowns.push(UnknownFile {
                staged_path: entry.staged_path.to_string_lossy().to_string(),
                rel_path: entry.rel_path.clone(),
                extension: ext,
                filename,
                size: entry.size,
            });
        }
    }

    result.warnings.extend(cut_short_warning(&cut_short));

    logger.info(&format!(
        "Distributed: {} videos, {} photos, {} duplicates skipped",
        result.videos_moved, result.photos_moved, result.dups_skipped
    ));

    Ok((result, unknowns))
}

/// Widen the import's date range to include `date`.
fn note_date(result: &mut DistributeResult, date: String) {
    if result.earliest_date.as_ref().is_none_or(|e| date < *e) {
        result.earliest_date = Some(date.clone());
    }
    if result.latest_date.as_ref().is_none_or(|l| date > *l) {
        result.latest_date = Some(date);
    }
}

/// One message for all of them: every time the car is switched off can cut
/// short a clip of each camera.
fn cut_short_warning(files: &[String]) -> Option<String> {
    let what = match files.len() {
        0 => return None,
        1 => "1 recording was cut short or is damaged, so a part is missing from its video.".to_string(),
        n => format!("{n} recordings were cut short or are damaged, so parts are missing from their videos."),
    };
    Some(format!(
        "{what} This can happen when the camera loses power. The unchanged AVI files are in the \"{AVI_FOLDER}\" folder: {}",
        files.join(", ")
    ))
}

struct PlacedAvi {
    /// The AVI is new in the archive.
    kept: bool,
    mp4: Mp4,
}

enum Mp4 {
    /// `incomplete` as in `avi::Converted`.
    Made { path: PathBuf, incomplete: bool },
    /// An earlier import made it.
    Known,
    Failed(AppError),
}

/// Make an MP4 of a staged AVI in `Videos`, then move the AVI, unchanged, to
/// its own folder. The AVI is kept even if there is no MP4.
///
/// If the MP4 is there but the AVI isn't, the user removed the AVI, so it isn't
/// brought back. After an interrupted import that isn't certain, so then it is.
fn place_avi(
    entry: &FileEntry,
    filename: &str,
    root: &Path,
    recovering: bool,
) -> Result<PlacedAvi, AppError> {
    let folder = root.join(AVI_FOLDER);
    let videos = root.join("Videos");
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let mut path = videos.join(format!("{stem}.mp4"));
    let mut n = 0u32;
    let mut known = false;
    while !known && path.try_exists()? {
        known = avi::source_hash(&path) == Some(entry.source_hash);
        if !known {
            n += 1;
            path = videos.join(format!("{stem}_{n}.mp4"));
        }
    }
    let mp4 = if known {
        Mp4::Known
    } else {
        match avi::convert(&entry.staged_path, &entry.source_hash, &path) {
            Ok(made) => Mp4::Made { path, incomplete: made.incomplete },
            Err(e) => Mp4::Failed(e),
        }
    };

    let free = free_destination(&folder, filename, &entry.source_hash)?;
    let kept = match free {
        Some(dest) if !known || recovering => {
            fs::create_dir_all(&folder)?;
            move_file(&entry.staged_path, &dest)?;
            true
        }
        _ => {
            fs::remove_file(&entry.staged_path)?;
            false
        }
    };
    Ok(PlacedAvi { kept, mp4 })
}

/// Keep VIOFO's protected-recording evidence when otherwise flattening imports.
/// This also prevents a normal and protected same-name file overwriting or
/// deduplicating each other solely because their source directories differed.
fn video_destination(videos: &Path, source_relative: &Path) -> PathBuf {
    let viofo = source_relative
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(crate::scan::viofo::is_viofo_filename);
    if viofo && crate::scan::viofo::is_read_only_path(source_relative) {
        videos.join("RO")
    } else {
        videos.to_path_buf()
    }
}

/// Where a file can go in `dest_dir`, or `None` if it is already there. A
/// different file with the same name is kept, so the new one gets a number,
/// which `scan::naming::split_copy_number` reads back.
fn free_destination(
    dest_dir: &Path,
    filename: &str,
    hash: &[u8; 32],
) -> Result<Option<PathBuf>, AppError> {
    let (stem, ext) = match filename.rsplit_once('.') {
        Some((stem, ext)) => (stem, format!(".{ext}")),
        None => (filename, String::new()),
    };
    let mut path = dest_dir.join(filename);
    let mut n = 0u32;
    while path.exists() {
        // Earlier copies count too, or every import would add another one.
        if hasher::hash_file(&path)? == *hash {
            return Ok(None);
        }
        n += 1;
        path = dest_dir.join(format!("{stem}_{n}{ext}"));
    }
    Ok(Some(path))
}

/// Move a file to the destination directory. Returns its new path, or `None`
/// if the same file was already there.
fn move_to_destination(
    entry: &FileEntry,
    dest_dir: &Path,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>, AppError> {
    let filename = Path::new(&entry.rel_path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    let Some(dest_path) = free_destination(dest_dir, &filename, &entry.source_hash)? else {
        let _ = fs::remove_file(&entry.staged_path);
        logger.info(&format!("Skipped duplicate: {filename}"));
        return Ok(None);
    };
    move_file(&entry.staged_path, &dest_path)?;
    logger.info(&format!(
        "Moved {} -> {}",
        entry.rel_path,
        dest_path.display()
    ));

    let saved_as = dest_path.file_name().unwrap_or_default().to_string_lossy();
    if saved_as != filename {
        let msg = format!(
            "The archive already had a different file named {filename}, so both were kept. The new one is {saved_as}."
        );
        logger.warn(&format!("Name collision: {} from the source. {msg}", entry.rel_path));
        let _ = app.emit(
            "import:warning",
            ImportWarning {
                message: msg.clone(),
                source_label: String::new(),
            },
        );
        warnings.push(msg);
    }

    Ok(Some(dest_path))
}

/// Move a file, falling back to copy+verify+delete for cross-volume moves.
fn move_file(src: &Path, dst: &Path) -> Result<(), AppError> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }

    // Cross-volume fallback: copy with hash verification
    let (src_hash, _) = hasher::copy_and_hash(dst, src)?;
    let dst_hash = hasher::hash_file(dst)?;
    if src_hash != dst_hash {
        let _ = fs::remove_file(dst);
        return Err(AppError::Internal(
            "hash mismatch in cross-volume move fallback".into(),
        ));
    }
    fs::remove_file(src)?;
    Ok(())
}

/// Apply user decisions for unknown files.
pub(crate) fn apply_unknown_decisions(
    decisions: &[UnknownFileDecision],
    root_path: &Path,
    config: &mut ImportConfig,
    logger: &mut ImportLogger,
) -> Result<u32, AppError> {
    let other_dir = root_path.join("Other");
    let mut count = 0u32;

    for decision in decisions {
        let staged_path = Path::new(&decision.staged_path);
        if !staged_path.exists() {
            logger.warn(&format!(
                "Unknown file no longer exists, skipping: {}",
                decision.staged_path
            ));
            continue;
        }

        let filename = staged_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        match decision.action {
            UnknownFileAction::DeleteFilename => {
                let _ = fs::remove_file(staged_path);
                config.add_ignored_filename(&filename, root_path)?;
                logger.info(&format!(
                    "Deleted unknown file and added to ignored filenames: {filename}"
                ));
            }
            UnknownFileAction::DeleteExtension => {
                let ext = Path::new(&filename)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_default();
                let _ = fs::remove_file(staged_path);
                config.add_ignored_extension(&ext, root_path)?;
                logger.info(&format!(
                    "Deleted unknown file and added {ext} to ignored extensions"
                ));
            }
            UnknownFileAction::MoveToOther => {
                fs::create_dir_all(&other_dir)?;
                let dest = other_dir.join(&filename);
                move_file(staged_path, &dest)?;
                logger.info(&format!("Moved unknown file to Other/: {filename}"));
            }
        }

        count += 1;
    }

    Ok(count)
}

/// Extract a date string from a Wolf Box filename like `2026_04_08_163201_00_F.MP4`.
/// Returns `"2026-04-08"` format for easy sorting and display.
fn extract_date_from_filename(filename: &str) -> Option<String> {
    let stem = Path::new(filename).file_stem()?.to_string_lossy();
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() < 3 {
        return None;
    }
    let year = parts[0];
    let month = parts[1];
    let day = parts[2];
    // Validate they look like numbers
    if year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && year.chars().all(|c| c.is_ascii_digit())
        && month.chars().all(|c| c.is_ascii_digit())
        && day.chars().all(|c| c.is_ascii_digit())
    {
        Some(format!("{year}-{month}-{day}"))
    } else {
        None
    }
}

#[cfg(test)]
mod viofo_destination_tests {
    use super::*;

    #[test]
    fn protected_viofo_import_preserves_context_without_changing_other_cameras() {
        let videos = Path::new("Videos");
        for path in [
            "RO/2020_0101_120000_F.MP4",
            "DCIM/ro/2020_0101_120000_R.MP4",
        ] {
            let destination = video_destination(videos, Path::new(path));
            assert_eq!(destination, videos.join("RO"));
            let imported = destination.join(Path::new(path).file_name().unwrap());
            assert_eq!(
                crate::scan::naming::parse_path(&imported)
                    .unwrap()
                    .event_mode,
                crate::scan::naming::EventMode::Event
            );
        }
        for path in [
            "DCIM/2020_0101_120000_F.MP4",
            "ROAD/2020_0101_120000_F.MP4",
            "RO/2020_01_01_120000_00_F.MP4",
        ] {
            assert_eq!(video_destination(videos, Path::new(path)), videos);
        }
    }
}

#[cfg(test)]
mod avi_tests {
    use super::*;
    use crate::avi::tests::sample;

    const NAME: &str = "19068_20261230T102353_FR_NRML_NP";

    struct Archive(tempfile::TempDir);

    impl Archive {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir(dir.path().join("Videos")).unwrap();
            Archive(dir)
        }

        fn import(&self, bytes: &[u8], recovering: bool) -> PlacedAvi {
            let staged_path = self.0.path().join("staged");
            fs::write(&staged_path, bytes).unwrap();
            let entry = FileEntry {
                rel_path: format!("{NAME}.avi"),
                size: bytes.len() as u64,
                source_hash: hasher::hash_file(&staged_path).unwrap(),
                staged_path,
                verified: true,
            };
            let placed = place_avi(&entry, &entry.rel_path, self.0.path(), recovering).unwrap();
            assert!(!entry.staged_path.exists());
            placed
        }

        fn avi(&self, suffix: &str) -> PathBuf {
            self.0.path().join(AVI_FOLDER).join(format!("{NAME}{suffix}.avi"))
        }

        fn mp4(&self, suffix: &str) -> PathBuf {
            self.0.path().join("Videos").join(format!("{NAME}{suffix}.mp4"))
        }
    }

    #[test]
    fn keeps_the_avi_unchanged_and_makes_an_mp4_once() {
        let a = Archive::new();
        let first = a.import(&sample(1), false);
        assert!(first.kept && matches!(first.mp4, Mp4::Made { path, incomplete: false } if path == a.mp4("")));
        assert_eq!(fs::read(a.avi("")).unwrap(), sample(1));

        let again = a.import(&sample(1), false);
        assert!(!again.kept && matches!(again.mp4, Mp4::Known));

        // Another recording with the same name.
        let other = a.import(&sample(2), false);
        assert!(other.kept && matches!(other.mp4, Mp4::Made { path, .. } if path == a.mp4("_1")));
        assert_eq!(fs::read(a.avi("_1")).unwrap(), sample(2));
        assert!(matches!(a.import(&sample(2), false).mp4, Mp4::Known));
        assert_eq!(fs::read_dir(a.0.path().join("Videos")).unwrap().count(), 2);
    }

    #[test]
    fn a_removed_avi_stays_removed_unless_an_import_was_interrupted() {
        let a = Archive::new();
        a.import(&sample(1), false);
        fs::remove_file(a.avi("")).unwrap();
        assert!(!a.import(&sample(1), false).kept);
        assert!(!a.avi("").exists());
        assert!(a.import(&sample(1), true).kept);
        assert_eq!(fs::read(a.avi("")).unwrap(), sample(1));
    }

    #[test]
    fn a_deleted_mp4_is_made_again() {
        let a = Archive::new();
        a.import(&sample(1), false);
        fs::remove_file(a.mp4("")).unwrap();
        assert!(matches!(a.import(&sample(1), false).mp4, Mp4::Made { .. }));
    }

    #[test]
    fn an_mp4_from_elsewhere_never_costs_the_avi() {
        let a = Archive::new();
        fs::write(a.mp4(""), b"made with ffmpeg").unwrap();
        assert!(a.import(&sample(1), false).kept);
        assert_eq!(fs::read(a.mp4("")).unwrap(), b"made with ffmpeg");
        assert!(a.mp4("_1").exists());
    }

    #[test]
    fn a_recording_that_was_cut_short_is_kept_and_reported() {
        let a = Archive::new();
        let whole = sample(1);
        let cut = &whole[..whole.len() - 20];
        let placed = a.import(cut, false);
        assert!(placed.kept && matches!(placed.mp4, Mp4::Made { incomplete: true, .. }));
        assert_eq!(fs::read(a.avi("")).unwrap(), cut);

        assert_eq!(cut_short_warning(&[]), None);
        let one = cut_short_warning(&["a.avi".into()]).unwrap();
        assert!(one.starts_with("1 recording was") && one.ends_with(": a.avi"));
        let two = cut_short_warning(&["a.avi".into(), "b.avi".into()]).unwrap();
        assert!(two.starts_with("2 recordings were") && two.ends_with(": a.avi, b.avi"));
    }

    #[test]
    fn an_avi_that_cannot_be_converted_is_still_kept() {
        let a = Archive::new();
        let placed = a.import(b"damaged", false);
        assert!(placed.kept && matches!(placed.mp4, Mp4::Failed(_)));
        assert_eq!(fs::read(a.avi("")).unwrap(), b"damaged");
        assert!(!a.mp4("").exists());
    }
}

#[cfg(test)]
mod name_clash_tests {
    use super::*;

    #[test]
    fn different_files_are_numbered_and_known_ones_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let name = "NO20260103-120010-000001F.MP4";
        let put = |content: &str| {
            let new = dir.path().join("new");
            fs::write(&new, content).unwrap();
            let hash = hasher::hash_file(&new).unwrap();
            let free = free_destination(dir.path(), name, &hash).unwrap();
            free.map(|path| {
                fs::rename(&new, &path).unwrap();
                path.file_name().unwrap().to_string_lossy().into_owned()
            })
        };
        assert_eq!(put("a").as_deref(), Some(name));
        assert_eq!(put("a"), None);
        assert_eq!(put("b").as_deref(), Some("NO20260103-120010-000001F_1.MP4"));
        assert_eq!(put("b"), None);
        assert_eq!(put("c").as_deref(), Some("NO20260103-120010-000001F_2.MP4"));
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"a");
    }
}
