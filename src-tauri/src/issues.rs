//! Tauri commands backing the IssuesView — operations on flagged files.
//!
//! v1 action: move-to-trash. Uses `flatpak::move_to_trash` so the file lands in
//! the OS recycle bin (Windows) / Trash (macOS) / freedesktop.org trash
//! (Linux), recoverable from there for the usual OS-level retention
//! window. Never permanently deletes.

use crate::archive::{require_db, ArchiveSlot};
use crate::error::AppError;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use tauri::State;

#[tauri::command]
pub fn issues_delete_to_trash(path: String) -> Result<(), AppError> {
    let p = Path::new(&path);
    if !p.exists() {
        return Err(AppError::Internal(format!(
            "file no longer exists: {}",
            p.display()
        )));
    }
    crate::flatpak::move_to_trash(p)
        .map_err(|e| AppError::Internal(format!("could not move to trash: {e}")))
}

/// Drop the library's record of clips whose files were all just deleted
/// from the Issues tab, so they don't linger until the next scan.
/// Returns how many were removed.
#[tauri::command]
pub async fn issues_forget_deleted_segments(
    segment_ids: Vec<String>,
    slot: State<'_, ArchiveSlot>,
) -> Result<usize, AppError> {
    let db = require_db(&slot)?;
    let mut conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    forget_deleted_segments(&mut conn, db.archive_root(), &segment_ids)
}

/// A row goes only if its main recording really is gone from a library
/// that is still reachable. A deleted original's placeholder has an empty
/// path, which resolves to the library folder itself, so it is kept.
fn forget_deleted_segments(
    conn: &mut Connection,
    archive_root: &Path,
    segment_ids: &[String],
) -> Result<usize, AppError> {
    if !archive_root.is_dir() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut gone = Vec::new();
    for id in segment_ids {
        let master: Option<String> = tx
            .query_row(
                "SELECT master_path FROM segments WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(master) = master else { continue };
        let file = crate::paths::from_archive_relative(&master, archive_root);
        if !matches!(file.try_exists(), Ok(false)) {
            continue;
        }
        gone.push(id.clone());
    }
    crate::db::trip_changes::before_removing(&tx, &gone);
    let mut removed = 0;
    for id in &gone {
        tx.execute("DELETE FROM tags WHERE segment_id = ?1", params![id])?;
        tx.execute("DELETE FROM scan_runs WHERE segment_id = ?1", params![id])?;
        removed += tx.execute("DELETE FROM segments WHERE id = ?1", params![id])?;
    }
    tx.commit()?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clips_whose_file_is_gone_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kept.MP4"), b"x").unwrap();
        let db = crate::db::open_in_memory().unwrap();
        let mut conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms)
             VALUES ('t', 0, 1, 0)",
            [],
        )
        .unwrap();
        for (id, path) in [("gone", "gone.MP4"), ("kept", "kept.MP4"), ("placeholder", "")] {
            conn.execute(
                "INSERT INTO segments
                    (id, trip_id, start_time_ms, duration_s, master_path, last_seen_ms)
                 VALUES (?1, 't', 0, 0, ?2, 0)",
                params![id, path],
            )
            .unwrap();
        }
        let ids = ["gone", "kept", "placeholder", "unknown"].map(String::from);

        // An unplugged library must not look like deleted files.
        let unplugged = dir.path().join("not-mounted");
        assert_eq!(forget_deleted_segments(&mut conn, &unplugged, &ids).unwrap(), 0);

        assert_eq!(forget_deleted_segments(&mut conn, dir.path(), &ids).unwrap(), 1);
        let left: Vec<String> = conn
            .prepare("SELECT id FROM segments ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, ["kept", "placeholder"]);
    }
}
