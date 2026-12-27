//! Rules shared by every command that deletes footage.
//!
//! The library must never forget a file that is still on disk: whatever
//! can't be moved to the trash keeps its database row, so it stays visible
//! and the user can retry.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::error::AppError;

/// Tag that marks a clip as worth preserving.
const KEEP_TAG: &str = "keep";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteFailure {
    pub path: String,
    pub message: String,
}

/// Moves one file to the trash. A parameter so tests can make it fail.
pub type TrashFn<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

/// Every file of one clip. The frontend knows all cameras; the database
/// only the main one (archive-relative, empty once the originals are gone).
pub fn segment_files(
    in_memory_paths: &HashMap<String, Vec<String>>,
    segment_id: &str,
    master_path: &str,
    archive_root: &Path,
) -> Vec<PathBuf> {
    match in_memory_paths.get(segment_id) {
        Some(paths) if !paths.is_empty() => paths.iter().map(PathBuf::from).collect(),
        _ if master_path.is_empty() => Vec::new(),
        _ => vec![crate::paths::from_archive_relative(master_path, archive_root)],
    }
}

/// Trash these files, recording failures. Returns whether none are left on
/// disk; files that were already gone count as success.
pub fn trash_files(
    files: &[PathBuf],
    trash: TrashFn,
    trashed: &mut usize,
    failures: &mut Vec<DeleteFailure>,
) -> bool {
    let mut all_gone = true;
    for file in files {
        let result = match file.try_exists() {
            Ok(false) => continue,
            Ok(true) => trash(file),
            Err(e) => Err(e.to_string()),
        };
        match result {
            Ok(()) => *trashed += 1,
            Err(message) => {
                all_gone = false;
                failures.push(DeleteFailure {
                    path: file.to_string_lossy().into_owned(),
                    message,
                });
            }
        }
    }
    all_gone
}

/// With the archive unplugged every file looks already gone, which would
/// wipe the library's records of footage that still exists.
pub fn ensure_archive_reachable(archive_root: &Path) -> Result<(), AppError> {
    if archive_root.is_dir() {
        Ok(())
    } else {
        Err(AppError::Internal(format!(
            "nothing was deleted, the archive folder can't be reached: {}",
            archive_root.display()
        )))
    }
}

/// Refuse to delete clips tagged Keep unless the user accepted it.
pub fn ensure_no_kept_clips(
    conn: &Connection,
    segment_ids: &[String],
    accept_kept: bool,
) -> Result<(), AppError> {
    if accept_kept {
        return Ok(());
    }
    let mut stmt = conn
        .prepare("SELECT EXISTS (SELECT 1 FROM tags WHERE segment_id = ?1 AND name = ?2)")?;
    let mut kept = 0;
    for id in segment_ids {
        if stmt.query_row(params![id, KEEP_TAG], |r| r.get::<_, bool>(0))? {
            kept += 1;
        }
    }
    if kept == 0 {
        Ok(())
    } else {
        Err(AppError::KeptClips(kept))
    }
}
