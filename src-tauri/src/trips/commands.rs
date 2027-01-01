use std::collections::HashMap;
use std::path::PathBuf;

use tauri::State;
use uuid::Uuid;

use crate::app_settings::AppSettingsHandle;
use crate::archive::{require_db, ArchiveSlot};
use crate::db::{self, DbHandle};
use crate::deletion::{self, DeleteFailure, TrashFn};
use crate::error::AppError;
use crate::model::Trip;
use crate::trips::merge::{
    self, MergeReport, TimelapseMergeAssessment, TimelapseMergeStrategy,
};

/// Return every trip whose source segments have all been deleted but
/// which still has at least one `timelapse_jobs` row. The frontend
/// merges these with the scan-derived trip list so the timelapse
/// archive is always reachable in the sidebar — segment deletion is
/// allowed to free disk without making the trip vanish from the UI.
#[tauri::command]
pub async fn list_archive_only_trips(
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<Trip>, AppError> {
    let db = require_db(&slot)?;
    let conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    db::segments::list_archive_only_trips(&conn)
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteTripReport {
    /// How many source-segment channel files were moved to trash.
    pub segment_files_trashed: usize,
    /// How many timelapse pre-render `.mp4` files were moved to trash.
    pub timelapse_files_trashed: usize,
    /// `timelapse_jobs` rows removed (one per (tier, channel)).
    pub timelapse_jobs_removed: usize,
    /// Whether the trip itself was deleted. False if any of its files are
    /// still on disk; the trip then keeps whatever those files belong to.
    pub trip_removed: bool,
    /// Segments whose files are all gone.
    pub removed_segment_ids: Vec<String>,
    pub failures: Vec<DeleteFailure>,
}

/// Wholesale "delete this entire trip" — moves every source MP4 and
/// every timelapse pre-render to the OS trash, then removes all
/// associated DB rows (`tags`, `scan_runs`, `segments`, `timelapse_jobs`,
/// `trips`). This is the only path that ever removes a timelapse; the
/// per-segment delete leaves the archive intact by design.
///
/// `in_memory_paths` maps segment_id → channel paths (the frontend
/// knows the full channel list from its in-memory trips). Segments
/// not in that map fall back to the `master_path` stored on their row.
///
/// Refuses if any clip is tagged Keep and `accept_kept` is false, or while
/// one of the trip's timelapses is being made, since the encoder would
/// leave a file behind that belongs to no trip.
#[tauri::command]
pub async fn delete_trip(
    trip_id: String,
    in_memory_paths: HashMap<String, Vec<String>>,
    accept_kept: bool,
    slot: State<'_, ArchiveSlot>,
) -> Result<DeleteTripReport, AppError> {
    let db = require_db(&slot)?;
    delete_trip_files(
        &db,
        &trip_id,
        &in_memory_paths,
        accept_kept,
        &crate::flatpak::move_to_trash,
    )
}

fn delete_trip_files(
    db: &DbHandle,
    trip_id: &str,
    in_memory_paths: &HashMap<String, Vec<String>>,
    accept_kept: bool,
    trash: TrashFn,
) -> Result<DeleteTripReport, AppError> {
    let archive_root = db.archive_root();
    deletion::ensure_archive_reachable(archive_root)?;
    let mut report = DeleteTripReport::default();

    // Phase 1: gather every file under a single lock so the snapshot is
    // consistent.
    let segments: Vec<(String, Vec<PathBuf>)>;
    let jobs: Vec<(String, String, Vec<PathBuf>)>;
    {
        let conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        let encoding: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM timelapse_jobs WHERE trip_id = ?1 AND status = ?2)",
            rusqlite::params![trip_id, db::timelapse_jobs::STATUS_RUNNING],
            |r| r.get(0),
        )?;
        if encoding {
            return Err(AppError::Internal(
                "not deleted, this trip's timelapse is being made right now; \
                 wait for it to finish or stop it in the Timelapse tab"
                    .into(),
            ));
        }

        segments = conn
            .prepare("SELECT id, master_path FROM segments WHERE trip_id = ?1")?
            .query_map([trip_id], |r| {
                let (id, master): (String, String) = (r.get(0)?, r.get(1)?);
                let files = deletion::segment_files(in_memory_paths, &id, &master, archive_root);
                Ok((id, files))
            })?
            .collect::<Result<_, _>>()?;
        let ids: Vec<String> = segments.iter().map(|(id, _)| id.clone()).collect();
        deletion::ensure_no_kept_clips(&conn, &ids, accept_kept)?;

        // A NULL output_path means the encode never produced a file: there
        // is nothing to trash, but the row still goes.
        jobs = conn
            .prepare("SELECT tier, channel, output_path FROM timelapse_jobs WHERE trip_id = ?1")?
            .query_map([trip_id], |r| {
                let files = r
                    .get::<_, Option<String>>(2)?
                    .map(|rel| crate::paths::from_archive_relative(&rel, archive_root))
                    .into_iter()
                    .collect();
                Ok((r.get(0)?, r.get(1)?, files))
            })?
            .collect::<Result<_, _>>()?;
    }

    // Phase 2: trash files. A failure doesn't stop the rest, but whatever
    // is still on disk keeps its row.
    let segment_count = segments.len();
    for (id, files) in segments {
        let trashed = &mut report.segment_files_trashed;
        if deletion::trash_files(&files, archive_root, trash, trashed, &mut report.failures) {
            report.removed_segment_ids.push(id);
        }
    }
    let job_count = jobs.len();
    let mut removed_jobs = Vec::new();
    for (tier, channel, files) in jobs {
        let trashed = &mut report.timelapse_files_trashed;
        if deletion::trash_files(&files, archive_root, trash, trashed, &mut report.failures) {
            removed_jobs.push((tier, channel));
        }
    }

    // Phase 3: drop the rows of everything that is gone.
    let mut conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    if report.removed_segment_ids.len() == segment_count && removed_jobs.len() == job_count {
        let outcome = purge_trip_rows(&mut conn, trip_id)?;
        report.timelapse_jobs_removed = outcome.timelapse_jobs_removed;
        report.trip_removed = outcome.trip_removed;
        return Ok(report);
    }
    let tx = conn.transaction()?;
    db::trip_changes::before_removing(&tx, &report.removed_segment_ids);
    for id in &report.removed_segment_ids {
        tx.execute("DELETE FROM tags WHERE segment_id = ?1", [id])?;
        tx.execute("DELETE FROM scan_runs WHERE segment_id = ?1", [id])?;
        tx.execute("DELETE FROM segments WHERE id = ?1", [id])?;
    }
    for (tier, channel) in &removed_jobs {
        report.timelapse_jobs_removed += tx.execute(
            "DELETE FROM timelapse_jobs WHERE trip_id = ?1 AND tier = ?2 AND channel = ?3",
            [trip_id, tier, channel],
        )?;
    }
    tx.commit()?;
    Ok(report)
}

#[derive(Debug)]
struct PurgeOutcome {
    timelapse_jobs_removed: usize,
    trip_removed: bool,
}

/// Drop every DB row tied to a trip in a single transaction. Tags
/// first (no FK cascade in our schema), then scan_runs, segments,
/// timelapse_jobs, and finally the trip row itself. Pulled out of
/// `delete_trip` so tests can exercise the DB-only path without
/// involving the OS trash.
fn purge_trip_rows(
    conn: &mut rusqlite::Connection,
    trip_id: &str,
) -> Result<PurgeOutcome, AppError> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM tags WHERE trip_id = ?1
            OR segment_id IN (SELECT id FROM segments WHERE trip_id = ?1)",
        rusqlite::params![trip_id],
    )?;
    tx.execute(
        "DELETE FROM scan_runs WHERE segment_id IN
            (SELECT id FROM segments WHERE trip_id = ?1)",
        rusqlite::params![trip_id],
    )?;
    tx.execute(
        "DELETE FROM segments WHERE trip_id = ?1",
        rusqlite::params![trip_id],
    )?;
    let jobs_n = tx.execute(
        "DELETE FROM timelapse_jobs WHERE trip_id = ?1",
        rusqlite::params![trip_id],
    )?;
    let trip_n = tx.execute(
        "DELETE FROM trips WHERE id = ?1",
        rusqlite::params![trip_id],
    )?;
    tx.commit()?;
    Ok(PurgeOutcome {
        timelapse_jobs_removed: jobs_n,
        trip_removed: trip_n > 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use rusqlite::params;

    /// Seed a trip with one segment, one user tag, one trip-level tag,
    /// one scan_run, and one done timelapse_jobs row. Segment id is
    /// derived from `trip_id` so the helper can be called for multiple
    /// trips in the same DB without UNIQUE-constraint collisions.
    fn seed_trip(conn: &rusqlite::Connection, trip_id: &str) {
        let seg_id = format!("seg-{trip_id}");
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind, gps_supported, last_seen_ms)
             VALUES (?1, 0, 60000, 'wolfBox', 1, 1000)",
            params![trip_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO segments
                (id, trip_id, start_time_ms, duration_s, master_path, is_event,
                 camera_kind, gps_supported, last_seen_ms)
             VALUES (?1, ?2, 0, 60.0, '/v/a.mp4', 0, 'wolfBox', 1, 1000)",
            params![&seg_id, trip_id],
        )
        .unwrap();
        // Trip-level tag (note) and segment-level user tag (keep).
        conn.execute(
            "INSERT INTO tags (segment_id, trip_id, name, category, source, created_ms)
             VALUES (NULL, ?1, 'note', 'user', 'user', 1000)",
            params![trip_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tags (segment_id, trip_id, name, category, source, created_ms)
             VALUES (?1, NULL, 'keep', 'user', 'user', 1000)",
            params![&seg_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO scan_runs (segment_id, scan_id, version, ran_at_ms, status)
             VALUES (?1, 'motion', 1, 1000, 'done')",
            params![&seg_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO timelapse_jobs
                (trip_id, tier, channel, status, output_path, created_at_ms, completed_at_ms)
             VALUES (?1, '8x', 'F', 'done', '/tl/8x_F.mp4', 1500, 1500)",
            params![trip_id],
        )
        .unwrap();
    }

    fn count(conn: &rusqlite::Connection, sql: &str, trip_id: &str) -> i64 {
        conn.query_row(sql, params![trip_id], |r| r.get(0)).unwrap()
    }

    /// `seed_trip` with its files on disk, inside `root`.
    fn seed_trip_on_disk(db: &DbHandle, root: &std::path::Path) {
        let conn = db.lock().unwrap();
        seed_trip(&conn, "t");
        conn.execute("UPDATE segments SET master_path = 'a.mp4'", []).unwrap();
        conn.execute("UPDATE timelapse_jobs SET output_path = 'tl.mp4'", []).unwrap();
        for f in ["a.mp4", "tl.mp4"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
    }

    fn remove(p: &std::path::Path) -> Result<(), String> {
        std::fs::remove_file(p).map_err(|e| e.to_string())
    }

    #[test]
    fn trip_keeps_only_what_is_still_on_disk() {
        for (stuck, segments, jobs) in [("a.mp4", 1, 0), ("tl.mp4", 0, 1)] {
            let dir = tempfile::tempdir().unwrap();
            let db = crate::db::open_in_memory_with_root(dir.path()).unwrap();
            seed_trip_on_disk(&db, dir.path());
            let trash = |p: &std::path::Path| {
                if p.ends_with(stuck) {
                    Err("locked".to_string())
                } else {
                    remove(p)
                }
            };

            let none = HashMap::new();
            let report = delete_trip_files(&db, "t", &none, true, &trash).unwrap();
            assert!(!report.trip_removed);
            assert_eq!(report.failures.len(), 1);
            {
                let conn = db.lock().unwrap();
                let left = |t: &str| {
                    count(&conn, &format!("SELECT COUNT(*) FROM {t} WHERE trip_id = ?1"), "t")
                };
                assert_eq!((left("segments"), left("timelapse_jobs")), (segments, jobs));
            }

            // Retrying once the file is free finishes the job.
            let report = delete_trip_files(&db, "t", &none, true, &remove).unwrap();
            assert!(report.trip_removed);
            assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        }
    }

    #[test]
    fn trip_delete_is_refused_before_touching_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory_with_root(dir.path()).unwrap();
        seed_trip_on_disk(&db, dir.path());
        let none = HashMap::new();
        let never = |_: &std::path::Path| -> Result<(), String> { panic!("must not delete") };

        let kept = delete_trip_files(&db, "t", &none, false, &never);
        assert!(matches!(kept, Err(AppError::KeptClips(1))));

        db.lock()
            .unwrap()
            .execute("UPDATE timelapse_jobs SET status = 'running'", [])
            .unwrap();
        assert!(delete_trip_files(&db, "t", &none, true, &never).is_err());

        // An unplugged archive must not look like deleted files.
        std::fs::remove_dir_all(dir.path()).unwrap();
        assert!(delete_trip_files(&db, "t", &none, true, &never).is_err());
        assert_eq!(
            count(&db.lock().unwrap(), "SELECT COUNT(*) FROM segments WHERE trip_id = ?1", "t"),
            1
        );
    }

    #[test]
    fn purge_trip_rows_removes_everything_for_one_trip() {
        let db = open_in_memory().unwrap();
        let mut conn = db.lock().unwrap();
        seed_trip(&conn, "trip-A");
        seed_trip(&conn, "trip-B");

        let out = purge_trip_rows(&mut conn, "trip-A").unwrap();
        assert!(out.trip_removed);
        assert_eq!(out.timelapse_jobs_removed, 1);

        // trip-A is gone end-to-end.
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM trips WHERE id = ?1", "trip-A"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM segments WHERE trip_id = ?1", "trip-A"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM timelapse_jobs WHERE trip_id = ?1", "trip-A"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM tags WHERE trip_id = ?1", "trip-A"), 0);
        // Segment-level tags and scan_runs for trip-A's segment followed
        // it into oblivion.
        let seg_tag_n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tags WHERE segment_id = 'seg-trip-A'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(seg_tag_n, 0);
        let scan_run_n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM scan_runs WHERE segment_id = 'seg-trip-A'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(scan_run_n, 0);

        // trip-B is still intact.
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM trips WHERE id = ?1", "trip-B"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM timelapse_jobs WHERE trip_id = ?1", "trip-B"), 1);
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM segments WHERE trip_id = ?1", "trip-B"),
            1
        );
    }

    #[test]
    fn purge_trip_rows_handles_archive_only_trip() {
        // Archive-only: trip has timelapse_jobs but no segments. Purge
        // must succeed and return trip_removed=true / one job removed.
        let db = open_in_memory().unwrap();
        let mut conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind, gps_supported, last_seen_ms)
             VALUES ('trip-A', 0, 60000, 'wolfBox', 1, 1000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO timelapse_jobs
                (trip_id, tier, channel, status, output_path, created_at_ms, completed_at_ms)
             VALUES ('trip-A', '8x', 'F', 'done', '/tl/8x_F.mp4', 1500, 1500)",
            [],
        )
        .unwrap();

        let out = purge_trip_rows(&mut conn, "trip-A").unwrap();
        assert!(out.trip_removed);
        assert_eq!(out.timelapse_jobs_removed, 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM trips WHERE id = ?1", "trip-A"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM timelapse_jobs WHERE trip_id = ?1", "trip-A"), 0);
    }
}

/// Report what's possible with the existing timelapse outputs of the
/// to-be-merged trips. Returns `has_any_timelapses=false` (and an empty
/// `tuples` list) when the frontend can skip the dialog and merge
/// silently. Otherwise enumerates each (tier, channel) tuple at least
/// one source has, classifying as Concatenable (all sources have it)
/// or PartialOutputs (some do, some don't).
#[tauri::command]
pub async fn assess_trip_merge(
    primary_trip_id: String,
    absorbed_trip_ids: Vec<String>,
    slot: State<'_, ArchiveSlot>,
) -> Result<TimelapseMergeAssessment, AppError> {
    let db = require_db(&slot)?;
    let primary = parse_trip_uuid(&primary_trip_id)?;
    let absorbed = parse_trip_uuids(&absorbed_trip_ids)?;
    merge::assess_timelapse_merge(&db, primary, &absorbed)
}

/// Perform the merge: rewrite segments + tags + timelapse_jobs to point
/// at `primary_trip_id`, optionally concat existing timelapse outputs
/// per `strategy`, record one row per absorbed trip in
/// `manual_trip_merges` so the merge survives a folder rescan, and
/// rebuild the primary's `trips` row to span the union.
#[tauri::command]
pub async fn merge_trips(
    primary_trip_id: String,
    absorbed_trip_ids: Vec<String>,
    strategy: TimelapseMergeStrategy,
    slot: State<'_, ArchiveSlot>,
    settings: State<'_, AppSettingsHandle>,
) -> Result<MergeReport, AppError> {
    let db = require_db(&slot)?;
    let primary = parse_trip_uuid(&primary_trip_id)?;
    let absorbed = parse_trip_uuids(&absorbed_trip_ids)?;
    let ffmpeg_path = settings.read().ffmpeg_path;
    merge::merge_trips(&db, primary, &absorbed, strategy, ffmpeg_path)
}

fn parse_trip_uuid(s: &str) -> Result<Uuid, AppError> {
    Uuid::parse_str(s)
        .map_err(|e| AppError::Internal(format!("invalid trip UUID {s:?}: {e}")))
}

fn parse_trip_uuids(strs: &[String]) -> Result<Vec<Uuid>, AppError> {
    strs.iter().map(|s| parse_trip_uuid(s)).collect()
}
