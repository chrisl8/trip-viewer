use crate::error::AppError;
use crate::import::discovery::{is_footage, is_left_on_source, is_placeholder};
use crate::import::diskspace;
use crate::import::hasher;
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
) -> Result<(Vec<FileEntry>, u32), AppError> {
    let mut manifest: Vec<FileEntry> = Vec::new();
    let mut left_out = 0u32;

    for entry in WalkDir::new(source_path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !is_left_on_source(e))
    {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let entry = entry.map_err(|e| AppError::Internal(format!("walk source: {e}")))?;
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

    Ok((manifest, left_out))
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
    app: &tauri::AppHandle,
    logger: &mut ImportLogger,
) -> Result<(Vec<FileEntry>, u32), AppError> {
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

    let (mut manifest, left_out) = build_manifest(source_path, footage_only, cancel_flag)?;
    let total_size: u64 = manifest.iter().map(|e| e.size).sum();
    if left_out > 0 {
        logger.info(&format!("Leaving {left_out} other files on {}", source.label));
    }

    if manifest.is_empty() {
        logger.info(&format!("No files found in {}", source.path));
        return Ok((manifest, left_out));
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

    // Copy each file with hash verification
    let mut bytes_done: u64 = 0;
    let copy_start = Instant::now();
    let mut last_emit = Instant::now();
    let files_total = manifest.len() as u32;

    for i in 0..manifest.len() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(AppError::Internal("interrupted by user".into()));
        }

        let src_path = source_path.join(&manifest[i].rel_path);
        let dst_path = staging_dir.join(&manifest[i].rel_path);

        // Create parent directories
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Copy with hash
        let (src_hash, written) = hasher::copy_and_hash(&dst_path, &src_path)?;
        manifest[i].source_hash = src_hash;
        manifest[i].staged_path = dst_path.clone();

        logger.info(&format!(
            "Copied {} ({} bytes) sha256={}",
            manifest[i].rel_path,
            written,
            hasher::hash_hex(&src_hash)
        ));

        // Verify destination hash
        let dst_hash = hasher::hash_file(&dst_path)?;
        if src_hash != dst_hash {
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

        manifest[i].verified = true;
        bytes_done += manifest[i].size;

        // Emit throttled progress
        let now = Instant::now();
        let is_last = i + 1 == manifest.len();
        if is_last || now.duration_since(last_emit).as_millis() >= PROGRESS_THROTTLE_MS {
            let elapsed = copy_start.elapsed().as_secs_f64();
            let speed = if elapsed > 0.0 {
                bytes_done as f64 / elapsed
            } else {
                0.0
            };

            let _ = app.emit("import:progress", ImportProgress {
                phase: ImportPhase::Staging,
                source_label: source.label.clone(),
                files_done: (i + 1) as u32,
                files_total,
                bytes_done,
                bytes_total: total_size,
                current_file: manifest[i].rel_path.clone(),
                speed_bps: speed,
            });
            last_emit = now;
        }
    }

    logger.info(&format!(
        "Staged {} files ({}) from {}",
        manifest.len(),
        diskspace::format_bytes(total_size),
        source.label
    ));

    Ok((manifest, left_out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(root: &Path, footage_only: bool) -> (Vec<String>, u32) {
        let (manifest, left_out) =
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
}
