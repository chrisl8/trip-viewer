use crate::error::AppError;
use crate::import::discovery::{is_footage, is_left_on_source, is_placeholder};
use crate::import::diskspace;
use crate::import::hasher::{self, CopyError};
use crate::import::logger::ImportLogger;
use crate::import::types::{FileEntry, ImportPhase, ImportProgress, ImportSource};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tauri::Emitter;
use walkdir::WalkDir;

/// Minimum interval between progress events (66ms ≈ 15 updates/sec).
const PROGRESS_THROTTLE_MS: u128 = 66;

/// Added to a file's name in staging until its copy has been checked, so an
/// interrupted copy is never taken for a finished one.
pub(crate) const PARTIAL_SUFFIX: &str = ".tvpartial";

/// What was found on, or copied from, a source.
pub(crate) struct Staged {
    pub manifest: Vec<FileEntry>,
    /// Files that aren't footage, left where they are.
    pub left_out: u32,
    /// Files and folders that couldn't be read, with the reason. They are not
    /// in `manifest`.
    pub unreadable: Vec<String>,
    /// Clips and photos that an events-only import leaves on the card.
    pub clips_left: u32,
    pub photos_left: u32,
}

/// List the files to copy from `source_path`, and count the ones left out.
///
/// `footage_only` (SD cards) leaves settings, logs and anything else that
/// isn't a recording or photo where it is. A folder import lists every file,
/// so the user can say what to do with the unknown ones. Placeholders are
/// never listed or counted: they are empty, and would skew the progress.
fn build_manifest(
    source_path: &Path,
    footage_only: bool,
    cancel_flag: &AtomicBool,
) -> Result<Staged, AppError> {
    let mut manifest: Vec<FileEntry> = Vec::new();
    let mut unreadable = Vec::new();
    let mut left_out = 0u32;

    for entry in WalkDir::new(source_path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !is_left_on_source(e))
    {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.depth() == 0 => {
                return Err(AppError::Internal(format!("walk source: {e}")));
            }
            Err(e) => {
                let path = e.path().unwrap_or(source_path);
                let name = path.strip_prefix(source_path).unwrap_or(path).display().to_string();
                let why = e.io_error().map_or_else(|| e.to_string(), |io| io.to_string());
                unreadable.push(format!("{name}: {why}"));
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }

        let filename = entry.file_name().to_string_lossy();
        if is_placeholder(&filename) {
            continue;
        }
        // Saved separately, by `save_gps_logs`.
        let gps_log = crate::gps::mai70_log::is_log(entry.path());
        if gps_log || (footage_only && !is_footage(&filename)) {
            left_out += 1;
            continue;
        }

        let rel_path = entry
            .path()
            .strip_prefix(source_path)
            .map_err(|e| AppError::Internal(format!("relative path: {e}")))?
            .to_string_lossy()
            .to_string();

        manifest.push(FileEntry {
            rel_path,
            size: entry.metadata().map(|m| m.len()).unwrap_or(0),
            source_hash: [0u8; 32],
            staged_path: std::path::PathBuf::new(),
            verified: false,
        });
    }

    Ok(Staged { manifest, left_out, unreadable, clips_left: 0, photos_left: 0 })
}

/// Copy files from source to `.staging/<label>/`, computing and verifying
/// SHA-256 hashes for each one. Returns the manifest of staged files and how
/// many other files were left alone (see `build_manifest`).
/// On hash mismatch, returns a fatal error — the caller must NOT delete
/// anything from the source.
pub(crate) fn stage_source(
    source: &ImportSource,
    root_path: &Path,
    footage_only: bool,
    cancel_flag: &AtomicBool,
    events_only: bool,
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> Result<Staged, AppError> {
    logger.info(&format!(
        "Phase 1: Staging files from {} ({})",
        source.label, source.path
    ));
    let _ = app.emit("import:phase", super::types::ImportPhaseChange {
        phase: ImportPhase::Staging,
        source_label: source.label.clone(),
        message: format!("Staging files from {} ({})", source.label, source.path),
    });

    let source_path = Path::new(&source.path);

    let mut staged = build_manifest(source_path, footage_only, cancel_flag)?;
    if footage_only && events_only {
        // Filter before checking disk space and copying. The same reduced
        // manifest is used later for wiping, so unselected files remain on the card.
        let events = super::events::select_events(staged.manifest, logger);
        staged.manifest = events.selected;
        staged.clips_left = events.clips_left;
        staged.photos_left = events.photos_left;
    }
    let manifest = &staged.manifest;
    let left_out = staged.left_out;
    for file in &staged.unreadable {
        logger.warn(&format!("Skipped, couldn't be read: {file}"));
    }
    let total_size: u64 = manifest.iter().map(|e| e.size).sum();
    if left_out > 0 {
        logger.info(&format!("Leaving {left_out} other files on {}", source.label));
    }

    if manifest.is_empty() {
        logger.info(&format!("No files found in {}", source.path));
        return Ok(staged);
    }

    logger.info(&format!(
        "Found {} files ({}) in {}",
        manifest.len(),
        diskspace::format_bytes(total_size),
        source.path
    ));

    // Create staging directory and check free space
    let staging_dir = root_path.join(".staging").join(&source.label);
    fs::create_dir_all(&staging_dir)?;

    // An AVI also gets an MP4 of about the same size.
    let is_avi = |e: &&FileEntry| {
        let name = Path::new(&e.rel_path).file_name().unwrap_or_default();
        crate::scan::naming::parse_avi(&name.to_string_lossy()).is_some()
    };
    let needed = total_size + manifest.iter().filter(is_avi).map(|e| e.size).sum::<u64>();
    match diskspace::free_disk_space(&staging_dir) {
        Ok(free) if free < needed => {
            return Err(AppError::Internal(format!(
                "insufficient disk space: need {} bytes, have {} bytes free",
                needed, free
            )));
        }
        Err(e) => {
            logger.warn(&format!("Could not check free space: {e}"));
        }
        _ => {}
    }

    let mut bytes_done: u64 = 0;
    let copy_start = Instant::now();
    let mut last_emit = Instant::now();
    let files_total = manifest.len() as u32;

    let (copied, skipped) = copy_files(
        source_path,
        &staging_dir,
        staged.manifest,
        cancel_flag,
        logger,
        |files_done, entry| {
            bytes_done += entry.size;
            let now = Instant::now();
            let is_last = files_done == files_total;
            if !is_last && now.duration_since(last_emit).as_millis() < PROGRESS_THROTTLE_MS {
                return;
            }
            last_emit = now;
            let elapsed = copy_start.elapsed().as_secs_f64();
            let _ = app.emit("import:progress", ImportProgress {
                phase: ImportPhase::Staging,
                source_label: source.label.clone(),
                files_done,
                files_total,
                bytes_done,
                bytes_total: total_size,
                current_file: entry.rel_path.clone(),
                speed_bps: if elapsed > 0.0 { bytes_done as f64 / elapsed } else { 0.0 },
            });
        },
    )?;
    staged.manifest = copied;
    staged.unreadable.extend(skipped);

    logger.info(&format!(
        "Staged {} files ({}) from {}",
        staged.manifest.len(),
        diskspace::format_bytes(staged.manifest.iter().map(|e| e.size).sum()),
        source.label
    ));

    Ok(staged)
}

/// Copy each file to `staging_dir` and check the copy. Returns the verified
/// files, and the ones that couldn't be read. Those are skipped, because one
/// bad spot on a card must not hold back everything else on it.
fn copy_files(
    source_path: &Path,
    staging_dir: &Path,
    manifest: Vec<FileEntry>,
    cancel_flag: &AtomicBool,
    logger: &mut ImportLogger,
    mut on_progress: impl FnMut(u32, &FileEntry),
) -> Result<(Vec<FileEntry>, Vec<String>), AppError> {
    let mut copied = Vec::with_capacity(manifest.len());
    let mut unreadable = Vec::new();

    for (i, mut entry) in manifest.into_iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let src_path = source_path.join(&entry.rel_path);
        let dst_path = staging_dir.join(&entry.rel_path);
        let mut partial = dst_path.clone().into_os_string();
        partial.push(PARTIAL_SUFFIX);
        let partial = Path::new(&partial);

        // Create parent directories
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Copy with hash
        let (src_hash, written) = match hasher::copy_and_hash(partial, &src_path) {
            Ok(done) => done,
            Err(CopyError::Read(e)) => {
                let _ = fs::remove_file(partial);
                let msg = format!("{}: {e}", entry.rel_path);
                logger.warn(&format!("Skipped, couldn't be read: {msg}"));
                if is_gone(source_path) {
                    return Err(AppError::Internal(format!(
                        "The card or folder can't be read any more. Was it disconnected? It stopped at {msg}"
                    )));
                }
                unreadable.push(msg);
                on_progress((i + 1) as u32, &entry);
                continue;
            }
            Err(CopyError::Write(e)) => {
                let _ = fs::remove_file(partial);
                return Err(AppError::Internal(format!(
                    "{} couldn't be saved to the library: {e}",
                    entry.rel_path
                )));
            }
        };

        logger.info(&format!(
            "Copied {} ({} bytes) sha256={}",
            entry.rel_path,
            written,
            hasher::hash_hex(&src_hash)
        ));

        // Verify destination hash
        let dst_hash = hasher::hash_file(partial)?;
        if src_hash != dst_hash {
            let _ = fs::remove_file(partial);
            let msg = format!(
                "Hash mismatch after copying file!\n\
                 Source: {}\n\
                 Expected: {}\n\
                 Got:      {}\n\
                 This could indicate a failing SD card, bad USB connection, or disk error.\n\
                 The source has NOT been wiped. Your files are safe.",
                src_path.display(),
                hasher::hash_hex(&src_hash),
                hasher::hash_hex(&dst_hash),
            );
            logger.error(&msg);
            return Err(AppError::Internal(msg));
        }
        fs::rename(partial, &dst_path)?;

        entry.source_hash = src_hash;
        entry.staged_path = dst_path;
        entry.verified = true;
        on_progress((i + 1) as u32, &entry);
        copied.push(entry);
    }

    Ok((copied, unreadable))
}

/// Whether the source itself is gone, not just one file on it. An unplugged
/// card can leave an empty folder behind.
fn is_gone(source_path: &Path) -> bool {
    !fs::read_dir(source_path).is_ok_and(|mut entries| entries.any(|e| e.is_ok()))
}

// Test helpers let event-selection tests use the actual SD listing and copying steps.
#[cfg(test)]
pub(super) fn list_for_event_tests(source: &Path) -> Vec<FileEntry> {
    build_manifest(source, true, &AtomicBool::new(false)).unwrap().manifest
}

#[cfg(test)]
pub(super) fn copy_for_event_tests(
    source: &Path,
    staging: &Path,
    manifest: Vec<FileEntry>,
    logger: &mut ImportLogger,
) -> Vec<FileEntry> {
    let (copied, unreadable) =
        copy_files(source, staging, manifest, &AtomicBool::new(false), logger, |_, _| {}).unwrap();
    assert!(unreadable.is_empty());
    copied
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(root: &Path, footage_only: bool) -> (Vec<String>, u32) {
        let Staged { manifest, left_out, .. } =
            build_manifest(root, footage_only, &AtomicBool::new(false)).unwrap();
        let mut names: Vec<String> = manifest
            .into_iter()
            .map(|e| e.rel_path.replace('\\', "/"))
            .collect();
        names.sort();
        (names, left_out)
    }

    #[test]
    fn an_sd_import_copies_only_recordings_and_photos() {
        let card = tempfile::tempdir().unwrap();
        for f in [
            "cont_rec/a.MP4",
            "photo/b.jpg",
            "photo/.PreAllocFile_1",
            "SETTING/user.cfg",
            "device.uid",
            "System Volume Information/c.mp4",
        ] {
            let path = card.path().join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
        let footage = ["cont_rec/a.MP4", "photo/b.jpg"].map(String::from).to_vec();
        assert_eq!(listed(card.path(), true), (footage, 2));

        // A folder import still offers every real file, except a GPS log,
        // which is saved without asking.
        fs::write(card.path().join("GPSData000001.txt"), b"$V02\n").unwrap();
        let all = ["SETTING/user.cfg", "cont_rec/a.MP4", "device.uid", "photo/b.jpg"];
        assert_eq!(listed(card.path(), false), (all.map(String::from).to_vec(), 1));
    }

    #[test]
    fn camera_previews_stay_on_the_card() {
        let card = tempfile::tempdir().unwrap();
        for dir in [".s_Front", "Front", "Rear"] {
            let dir = card.path().join("Normal").join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("a.MP4"), b"x").unwrap();
        }
        let clips = ["Normal/Front/a.MP4", "Normal/Rear/a.MP4"].map(String::from).to_vec();
        for footage_only in [true, false] {
            assert_eq!(listed(card.path(), footage_only), (clips.clone(), 0));
        }
        // Unless that is the folder the user picked.
        let previews = card.path().join("Normal/.s_Front");
        assert_eq!(listed(&previews, false).0, ["a.MP4"]);
    }

    /// List a card, let `damage` change it, then copy what was listed.
    fn copy(
        card: &Path,
        staging: &Path,
        damage: impl FnOnce(),
    ) -> Result<(Vec<FileEntry>, Vec<String>), AppError> {
        let cancel = AtomicBool::new(false);
        let listed = build_manifest(card, true, &cancel).unwrap().manifest;
        damage();
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();
        copy_files(card, staging, listed, &cancel, &mut logger, |_, _| {})
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = WalkDir::new(dir)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_unreadable_file_does_not_stop_the_others() {
        let card = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        for f in ["a.MP4", "b.MP4", "c.MP4"] {
            fs::write(card.path().join(f), f).unwrap();
        }
        let bad = card.path().join("b.MP4");
        let (copied, unreadable) =
            copy(card.path(), staging.path(), || fs::remove_file(bad).unwrap()).unwrap();

        assert_eq!(unreadable.len(), 1);
        assert!(unreadable[0].starts_with("b.MP4: "));
        assert_eq!(copied.len(), 2);
        assert!(copied.iter().all(|e| e.verified && e.staged_path.is_file()));
        assert_eq!(files_in(staging.path()), ["a.MP4", "c.MP4"]);
    }

    /// Reading a folder as a file fails after it was opened, like a bad sector.
    #[cfg(unix)]
    #[test]
    fn a_read_that_fails_midway_leaves_nothing_in_staging() {
        let card = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let bad = card.path().join("a.MP4");
        fs::write(&bad, b"x").unwrap();
        let (copied, unreadable) = copy(card.path(), staging.path(), || {
            fs::remove_file(&bad).unwrap();
            fs::create_dir(&bad).unwrap();
        })
        .unwrap();
        assert_eq!((copied.len(), unreadable.len()), (0, 1));
        assert!(files_in(staging.path()).is_empty());
    }

    #[test]
    fn a_card_that_is_gone_stops_the_import() {
        let card = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        for f in ["a.MP4", "b.MP4"] {
            fs::write(card.path().join(f), f).unwrap();
        }
        let gone = copy(card.path(), staging.path(), || {
            fs::remove_file(card.path().join("a.MP4")).unwrap();
            fs::remove_file(card.path().join("b.MP4")).unwrap();
        });
        assert!(gone.is_err_and(|e| e.to_string().contains("disconnected")));
    }

    #[test]
    fn a_full_or_broken_library_drive_stops_the_import() {
        let card = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        fs::write(card.path().join("a.MP4"), b"x").unwrap();
        // A folder in the way: the copy can't be written.
        fs::create_dir(staging.path().join(format!("a.MP4{PARTIAL_SUFFIX}"))).unwrap();
        let failed = copy(card.path(), staging.path(), || {});
        assert!(failed.is_err_and(|e| e.to_string().contains("couldn't be saved")));
    }
}
