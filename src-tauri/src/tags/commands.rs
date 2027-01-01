use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::OptionalExtension;
use tauri::State;

use crate::archive::{require_db, ArchiveSlot};
use crate::db::{self, DbHandle};
use crate::deletion::{self, DeleteFailure, TrashFn};
use crate::error::AppError;
use crate::scans::trip_places;
use crate::tags::vocabulary::{UserApplicableTag, USER_APPLICABLE_TAGS};
use crate::tags::Tag;

/// Return the developer-curated list of tags the user can apply from
/// the player tag bar and the Manage tab dropdowns. Fetched once at
/// app startup and cached in the frontend store.
#[tauri::command]
pub async fn list_user_applicable_tags() -> Vec<UserApplicableTag> {
    USER_APPLICABLE_TAGS.to_vec()
}

/// Return all tags attached to a trip: both trip-level tags and tags on
/// any segment belonging to the trip.
#[tauri::command]
pub async fn get_tags_for_trip(
    trip_id: String,
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<Tag>, AppError> {
    let db = require_db(&slot)?;
    let conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    db::tags::tags_for_trip(&conn, &trip_id)
}

/// Library-wide sidebar aggregation: `{ trip_id: { tag_name: count } }`.
/// Returned as nested maps rather than a flat list so the frontend can
/// render per-trip badges without client-side grouping.
#[tauri::command]
pub async fn get_tag_counts_by_trip(
    slot: State<'_, ArchiveSlot>,
) -> Result<HashMap<String, HashMap<String, i64>>, AppError> {
    let db = require_db(&slot)?;
    let conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    db::tags::all_trip_tag_counts(&conn)
}

/// Every tag in the DB. Used by the Manage tab for full-library
/// faceted browsing. Cheap compared to per-trip reloads at the scale
/// we expect (tens of thousands of tags, not millions).
#[tauri::command]
pub async fn get_all_tags(
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<Tag>, AppError> {
    let db = require_db(&slot)?;
    let conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    db::tags::all_tags(&conn)
}

/// Apply a user-source tag (e.g. `keep`) to a set of segments. Dedups:
/// segments that already have this user tag are skipped. Returns the
/// number of new tag rows inserted.
#[tauri::command]
pub async fn add_user_tag(
    segment_ids: Vec<String>,
    name: String,
    note: Option<String>,
    slot: State<'_, ArchiveSlot>,
) -> Result<usize, AppError> {
    let db = require_db(&slot)?;
    let mut conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    db::tags::insert_user_tag_for_segments(&mut conn, &segment_ids, &name, note.as_deref())
}

/// Remove a specific user-source tag from a set of segments. Returns
/// the number of rows deleted.
#[tauri::command]
pub async fn remove_user_tag(
    segment_ids: Vec<String>,
    name: String,
    slot: State<'_, ArchiveSlot>,
) -> Result<usize, AppError> {
    let db = require_db(&slot)?;
    let mut conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    db::tags::remove_user_tag_for_segments(&mut conn, &segment_ids, &name)
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteReport {
    pub segments_removed: usize,
    pub files_trashed: usize,
    pub failures: Vec<DeleteFailure>,
    /// Segments whose files are all gone. Any other requested segment still
    /// has a file on disk and keeps its row.
    pub removed_segment_ids: Vec<String>,
    /// Segment IDs that were converted to tombstones (kept on the
    /// timeline as hatched gaps because the trip has a completed
    /// timelapse archive). A subset of `removed_segment_ids`; the rest
    /// were hard-deleted.
    pub tombstoned_segment_ids: Vec<String>,
}

/// Move every channel file for the given segments to the OS trash,
/// then delete the segment rows (which cascades to tags + scan_runs).
/// Returns a per-file report so the UI can surface any paths that
/// couldn't be trashed (drive disconnected, permission denied, etc.).
///
/// Refuses, before touching any file, if a trip's timelapses are
/// incomplete and `accept_incomplete` is false, or if a segment is tagged
/// Keep and `accept_kept` is false.
#[tauri::command]
pub async fn delete_segments_to_trash(
    segment_ids: Vec<String>,
    in_memory_paths: HashMap<String, Vec<String>>,
    accept_incomplete: bool,
    accept_kept: bool,
    slot: State<'_, ArchiveSlot>,
) -> Result<DeleteReport, AppError> {
    let db = require_db(&slot)?;
    delete_segments(
        &db,
        &segment_ids,
        &in_memory_paths,
        accept_incomplete,
        accept_kept,
        &crate::flatpak::move_to_trash,
    )
}

pub(crate) fn delete_segments(
    db: &DbHandle,
    segment_ids: &[String],
    in_memory_paths: &HashMap<String, Vec<String>>,
    accept_incomplete: bool,
    accept_kept: bool,
    trash: TrashFn,
) -> Result<DeleteReport, AppError> {
    let archive_root = db.archive_root();
    deletion::ensure_archive_reachable(archive_root)?;
    let mut report = DeleteReport::default();

    let mut resolved: Vec<(String, Vec<PathBuf>)> = Vec::new();
    {
        let conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        deletion::ensure_no_kept_clips(&conn, segment_ids, accept_kept)?;
        crate::timelapse::coverage::ensure_originals_deletable(
            &conn,
            archive_root,
            segment_ids,
            in_memory_paths,
            accept_incomplete,
        )?;
        for seg_id in segment_ids {
            let master: Option<String> = conn
                .query_row(
                    "SELECT master_path FROM segments WHERE id = ?1",
                    rusqlite::params![seg_id],
                    |r| r.get(0),
                )
                .optional()?;
            let files = deletion::segment_files(
                in_memory_paths,
                seg_id,
                master.as_deref().unwrap_or_default(),
                archive_root,
            );
            resolved.push((seg_id.clone(), files));
        }
    }

    // Phase 1: trash the files. A segment with any file left on disk keeps
    // its DB row.
    for (seg_id, files) in resolved {
        if deletion::trash_files(&files, archive_root, trash, &mut report.files_trashed, &mut report.failures) {
            report.removed_segment_ids.push(seg_id);
        }
    }

    // Phase 2: update the DB. For each segment whose files were
    // successfully trashed, we either:
    //   (a) hard-delete the row, when the trip has no completed
    //       timelapse to play back across the deleted span; or
    //   (b) tombstone the row (`is_tombstone = 1`, master_path = '',
    //       size_bytes = NULL), preserving the time topology so the
    //       timeline can render a hatched gap and the player can
    //       auto-switch to a tier across the deleted range.
    //
    // After tombstoning, if a trip has zero surviving non-tombstone
    // segments AND a completed timelapse, we hard-delete its tombstones
    // so the trip flips cleanly to archive-only via the existing
    // `list_archive_only_trips` path (which keys on "no segment rows").
    // Tags and scan_runs always cascade via explicit delete because
    // sqlite FKs aren't declared on these tables.
    {
        let mut conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        let tx = conn.transaction()?;
        db::trip_changes::before_removing(&tx, &report.removed_segment_ids);

        // Trips that lost clips but live on in their timelapses.
        let mut archived_trips = std::collections::HashSet::new();

        // Trips touched by this delete — we'll re-check each at the
        // end to decide whether to flush remaining tombstones.
        let mut touched_trips: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        for seg_id in &report.removed_segment_ids {
            // Look up the trip and decide tombstone vs. hard-delete.
            // A row may already be missing if the user issued a delete
            // for a stale segment id; treat that as "nothing to do".
            let row: Option<(String,)> = tx
                .query_row(
                    "SELECT trip_id FROM segments WHERE id = ?1",
                    rusqlite::params![seg_id],
                    |r| Ok((r.get::<_, String>(0)?,)),
                )
                .ok();
            let Some((trip_id,)) = row else { continue };

            let has_done_timelapse: bool = tx.query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM timelapse_jobs
                    WHERE trip_id = ?1 AND status = ?2
                 )",
                rusqlite::params![&trip_id, crate::db::timelapse_jobs::STATUS_DONE],
                |r| r.get::<_, i64>(0),
            )? != 0;

            // Tags and scan_runs go either way — a tombstone has no
            // playable file to attach scan results or user tags to.
            // The places the clip passed are kept on the trip.
            if has_done_timelapse {
                trip_places::keep_clip_places(&tx, &trip_id, seg_id)?;
                archived_trips.insert(trip_id.clone());
            }
            tx.execute(
                "DELETE FROM tags WHERE segment_id = ?1",
                rusqlite::params![seg_id],
            )?;
            tx.execute(
                "DELETE FROM scan_runs WHERE segment_id = ?1",
                rusqlite::params![seg_id],
            )?;

            if has_done_timelapse {
                let n = tx.execute(
                    "UPDATE segments
                     SET is_tombstone = 1,
                         master_path = '',
                         size_bytes = NULL
                     WHERE id = ?1",
                    rusqlite::params![seg_id],
                )?;
                report.segments_removed += n;
                if n > 0 {
                    report.tombstoned_segment_ids.push(seg_id.clone());
                }
            } else {
                let n = tx.execute(
                    "DELETE FROM segments WHERE id = ?1",
                    rusqlite::params![seg_id],
                )?;
                report.segments_removed += n;
            }

            touched_trips.insert(trip_id);
        }

        // Per touched trip: if no surviving non-tombstone segments
        // remain, drop the tombstones so the trip flips to archive-only
        // (segment rows == 0). The timelapse_jobs guard on persist_and_gc
        // keeps the trip row alive on subsequent scans.
        for trip_id in &touched_trips {
            let surviving: i64 = tx.query_row(
                "SELECT COUNT(*) FROM segments
                 WHERE trip_id = ?1 AND is_tombstone = 0",
                rusqlite::params![trip_id],
                |r| r.get(0),
            )?;
            if surviving == 0 {
                tx.execute(
                    "DELETE FROM segments WHERE trip_id = ?1 AND is_tombstone = 1",
                    rusqlite::params![trip_id],
                )?;
                // The tombstones we just reported as such have been
                // hard-deleted under our feet; the frontend should
                // splice them out, not leave them in the timeline.
                report
                    .tombstoned_segment_ids
                    .retain(|id| {
                        // We don't know the seg→trip mapping here without
                        // a re-query, but it's small: any id whose row no
                        // longer exists has been folded into the archive.
                        let still_exists: i64 = tx
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM segments WHERE id = ?1)",
                                rusqlite::params![id],
                                |r| r.get(0),
                            )
                            .unwrap_or(0);
                        still_exists != 0
                    });
            }
        }

        // The files are already gone, so a problem here must not undo the
        // rest. The next Places scan tries again.
        for trip_id in &archived_trips {
            let retagged = db::places::list_places(&tx)
                .and_then(|places| trip_places::retag_trip(&tx, trip_id, &places));
            if let Err(e) = retagged {
                eprintln!("[tags] place tags for trip {trip_id} failed: {e}");
            }
        }

        tx.commit()?;
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory_with_root;

    #[test]
    fn segment_with_a_file_left_on_disk_stays_in_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_in_memory_with_root(dir.path()).unwrap();
        let mut paths = HashMap::new();
        db.lock()
            .unwrap()
            .execute(
                "INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms)
                 VALUES ('t', 0, 1, 0)",
                [],
            )
            .unwrap();
        for id in ["ok", "stuck"] {
            let files = ["F", "R"].map(|c| dir.path().join(format!("{id}_{c}.MP4")));
            for f in &files {
                std::fs::write(f, b"x").unwrap();
            }
            db.lock()
                .unwrap()
                .execute(
                    "INSERT INTO segments
                        (id, trip_id, start_time_ms, duration_s, master_path, last_seen_ms)
                     VALUES (?1, 't', 0, 1, ?2, 0)",
                    rusqlite::params![id, format!("{id}_F.MP4")],
                )
                .unwrap();
            paths.insert(
                id.to_string(),
                files.map(|f| f.to_string_lossy().into_owned()).to_vec(),
            );
        }
        let ids = ["ok", "stuck"].map(String::from);
        db.lock()
            .unwrap()
            .execute(
                "INSERT INTO tags (segment_id, name, category, source, created_ms)
                 VALUES ('ok', 'keep', 'user', 'user', 0)",
                [],
            )
            .unwrap();

        // Keep clips are refused before anything is touched.
        let never = |_: &std::path::Path| -> Result<(), String> { panic!("must not delete") };
        let refused = delete_segments(&db, &ids, &paths, true, false, &never);
        assert!(matches!(refused, Err(AppError::KeptClips(1))));

        let trash = |p: &std::path::Path| {
            if p.ends_with("stuck_R.MP4") {
                return Err("locked".to_string());
            }
            std::fs::remove_file(p).map_err(|e| e.to_string())
        };
        let report = delete_segments(&db, &ids, &paths, true, true, &trash).unwrap();
        assert_eq!(report.removed_segment_ids, ["ok"]);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.files_trashed, 3);
        let left: String = db
            .lock()
            .unwrap()
            .query_row("SELECT group_concat(id) FROM segments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, "stuck");
    }

    #[test]
    fn deleting_originals_keeps_the_places_on_the_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_in_memory_with_root(dir.path()).unwrap();
        let mut paths = HashMap::new();
        {
            let conn = db.lock().unwrap();
            // Only the first trip has a timelapse to live on in.
            conn.execute_batch(
                "INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms)
                 VALUES ('t', 0, 1, 0), ('gone', 0, 1, 0);
                 INSERT INTO timelapse_jobs (trip_id, tier, channel, status, created_at_ms)
                 VALUES ('t', '8x', 'F', 'done', 0);",
            )
            .unwrap();
            for (id, trip) in [("a", "t"), ("b", "t"), ("c", "gone")] {
                let file = dir.path().join(format!("{id}.MP4"));
                std::fs::write(&file, b"x").unwrap();
                conn.execute(
                    "INSERT INTO segments
                        (id, trip_id, start_time_ms, duration_s, master_path, last_seen_ms)
                     VALUES (?1, ?2, 0, 1, ?3, 0)",
                    rusqlite::params![id, trip, format!("{id}.MP4")],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO tags (segment_id, name, category, source, scan_id, created_ms)
                     VALUES (?1, 'place_1', 'place', 'system', 'gps_place', 0),
                            (?1, 'silent', 'audio', 'system', 'audio_rms', 0)",
                    [id],
                )
                .unwrap();
                paths.insert(id.to_string(), vec![file.to_string_lossy().into_owned()]);
            }
        }
        let trash = |p: &std::path::Path| std::fs::remove_file(p).map_err(|e| e.to_string());
        let ids = ["a", "b", "c"].map(String::from);
        let report = delete_segments(&db, &ids, &paths, true, false, &trash).unwrap();
        assert_eq!(report.removed_segment_ids.len(), 3);

        let tags = db::tags::all_tags(&db.lock().unwrap()).unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "place_1");
        assert_eq!(tags[0].trip_id.as_deref(), Some("t"));
        assert_eq!(tags[0].segment_id, None);
    }
}
