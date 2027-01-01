//! Library-wide storage summary. Powers the sidebar header line
//! "X GB used · Y GB reclaimable" and the click-to-filter list of
//! reclaimable trips.
//!
//! "Reclaimable" = a trip still has source segments on disk AND every
//! timelapse it should have is finished (see `timelapse::coverage`). Deleting the originals on such a
//! trip leaves the timelapse archive in place — that's the disk-reclaim
//! workflow this surface exists to advertise.

use std::path::Path;

use rusqlite::params;
use serde::Serialize;
use tauri::State;

use crate::archive::{require_db, ArchiveSlot};
use crate::avi_originals::AviSizes;
use crate::db;
use crate::error::AppError;
use crate::timelapse::coverage;

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryStorageSummary {
    /// Sum of all known segment sizes, all known timelapse output sizes and
    /// the AVI files. NULLs (unknown) contribute zero.
    pub total_bytes: i64,
    /// Originals (segments) only. Useful for the "X GB of originals" UI.
    pub originals_bytes: i64,
    /// Timelapse outputs only. Useful for the "Y MB of archive" UI.
    pub timelapse_bytes: i64,
    /// Untouched AVI files, kept next to the MP4s made from them.
    pub avi_bytes: i64,
    /// Bytes that would be freed by deleting originals on every
    /// reclaimable trip (see module-level comment for the definition).
    pub reclaimable_bytes: i64,
    /// Trip ids whose originals can be safely deleted right now —
    /// returned alongside the totals so the click-to-filter list view
    /// doesn't need a second roundtrip.
    pub reclaimable_trip_ids: Vec<String>,
}

#[tauri::command]
pub async fn get_library_storage_summary(
    slot: State<'_, ArchiveSlot>,
) -> Result<LibraryStorageSummary, AppError> {
    let db = require_db(&slot)?;
    let conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    compute_summary(&conn, db.archive_root())
}

pub(crate) fn compute_summary(
    conn: &rusqlite::Connection,
    archive_root: &Path,
) -> Result<LibraryStorageSummary, AppError> {
    let originals_bytes: i64 = conn.query_row(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM segments",
        [],
        |r| r.get(0),
    )?;
    let timelapse_bytes: i64 = conn.query_row(
        "SELECT COALESCE(SUM(output_size_bytes), 0) FROM timelapse_jobs",
        [],
        |r| r.get(0),
    )?;
    let avis = AviSizes::read(archive_root);
    // A finished timelapse is necessary but not sufficient; use it to
    // narrow the list before the per-trip disk check.
    let mut stmt = conn.prepare(
        "SELECT s.trip_id, COALESCE(SUM(s.size_bytes), 0)
         FROM segments s
         WHERE s.is_tombstone = 0 AND EXISTS (
             SELECT 1 FROM timelapse_jobs j
             WHERE j.trip_id = s.trip_id AND j.status = ?1
         )
         GROUP BY s.trip_id
         ORDER BY s.trip_id",
    )?;
    let (candidates, sizes): (Vec<String>, Vec<i64>) = stmt
        .query_map(params![db::timelapse_jobs::STATUS_DONE], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<(String, i64)>, _>>()?
        .into_iter()
        .unzip();
    let mut reclaimable_bytes = 0;
    let mut reclaimable_trip_ids = Vec::new();
    for (trip, size) in coverage::assess_trips(conn, archive_root, &candidates)?
        .into_iter()
        .zip(sizes)
    {
        if trip.is_complete() {
            reclaimable_bytes += size;
            if avis.total > 0 {
                reclaimable_bytes += avi_bytes_of(conn, &avis, &trip.trip_id)?;
            }
            reclaimable_trip_ids.push(trip.trip_id);
        }
    }
    Ok(LibraryStorageSummary {
        total_bytes: originals_bytes + timelapse_bytes + avis.total,
        originals_bytes,
        timelapse_bytes,
        avi_bytes: avis.total,
        reclaimable_bytes,
        reclaimable_trip_ids,
    })
}

/// Deleting a trip's originals takes their AVIs along.
fn avi_bytes_of(
    conn: &rusqlite::Connection,
    avis: &AviSizes,
    trip_id: &str,
) -> Result<i64, AppError> {
    let mut stmt =
        conn.prepare("SELECT master_path FROM segments WHERE trip_id = ?1 AND is_tombstone = 0")?;
    let masters = stmt
        .query_map([trip_id], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(masters.iter().map(|m| avis.beside(m)).sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::timelapse::coverage::test_support::TestArchive;
    use rusqlite::params;

    fn insert_trip(conn: &rusqlite::Connection, trip_id: &str) {
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind, gps_supported, last_seen_ms)
             VALUES (?1, 0, 60000, 'wolfBox', 1, 1000)",
            params![trip_id],
        )
        .unwrap();
    }

    fn insert_segment(
        conn: &rusqlite::Connection,
        seg_id: &str,
        trip_id: &str,
        size: Option<i64>,
    ) {
        conn.execute(
            "INSERT INTO segments
                (id, trip_id, start_time_ms, duration_s, master_path, is_event,
                 camera_kind, gps_supported, last_seen_ms, size_bytes)
             VALUES (?1, ?2, 0, 60.0, '/v/x.mp4', 0, 'wolfBox', 1, 1000, ?3)",
            params![seg_id, trip_id, size],
        )
        .unwrap();
    }

    fn insert_done_timelapse(
        conn: &rusqlite::Connection,
        trip_id: &str,
        tier: &str,
        channel: &str,
        size: Option<i64>,
    ) {
        conn.execute(
            "INSERT INTO timelapse_jobs
                (trip_id, tier, channel, status, output_path,
                 created_at_ms, completed_at_ms, output_size_bytes)
             VALUES (?1, ?2, ?3, 'done', '/tl/x.mp4', 1500, 1500, ?4)",
            params![trip_id, tier, channel, size],
        )
        .unwrap();
    }

    #[test]
    fn empty_library_is_all_zero() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        let s = compute_summary(&conn, Path::new("/nonexistent")).unwrap();
        assert_eq!(s.total_bytes, 0);
        assert_eq!(s.originals_bytes, 0);
        assert_eq!(s.timelapse_bytes, 0);
        assert_eq!(s.reclaimable_bytes, 0);
        assert!(s.reclaimable_trip_ids.is_empty());
    }

    #[test]
    fn totals_sum_segments_and_timelapses_with_nulls_as_zero() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        insert_trip(&conn, "t1");
        insert_segment(&conn, "s1", "t1", Some(1_000));
        insert_segment(&conn, "s2", "t1", Some(2_000));
        insert_segment(&conn, "s3", "t1", None); // unknown — contributes 0
        insert_done_timelapse(&conn, "t1", "8x", "F", Some(500));
        insert_done_timelapse(&conn, "t1", "8x", "I", None);

        let s = compute_summary(&conn, Path::new("/nonexistent")).unwrap();
        assert_eq!(s.originals_bytes, 3_000);
        assert_eq!(s.timelapse_bytes, 500);
        assert_eq!(s.total_bytes, 3_500);
    }

    #[test]
    fn reclaimable_includes_only_trips_with_every_timelapse_done() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        let archive = TestArchive::new();

        archive.add_trip(&conn, "complete", 1, "FIR");
        archive.add_all_done(&conn, "complete", "FIR");
        archive.add_trip(&conn, "partial", 5, "FIR");
        archive.add_done(&conn, "partial", "8x", "I");
        archive.add_trip(&conn, "none", 9, "FIR");

        let s = compute_summary(&conn, &archive.0).unwrap();
        assert_eq!(s.reclaimable_trip_ids, vec!["complete".to_string()]);
        assert_eq!(s.reclaimable_bytes, 1_000);
        assert_eq!(s.originals_bytes, 3_000);
    }

    #[test]
    fn avis_count_towards_the_total_and_their_trip() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        let archive = TestArchive::new();
        archive.add_trip(&conn, "t", 1, "F");
        std::fs::remove_file(archive.0.join(TestArchive::video(1, 'F'))).unwrap();
        let video = "19068_20260809T010000_FR_NRML_NP.mp4";
        let master = format!("Videos/{video}");
        conn.execute("UPDATE segments SET master_path = ?1", [&master]).unwrap();
        crate::avi_originals::tests::add(&archive.0, &video.replace(".mp4", ".avi"), Some(video), 1);
        let avi = crate::avi::tests::sample(1).len() as i64;

        let s = compute_summary(&conn, &archive.0).unwrap();
        assert_eq!((s.avi_bytes, s.total_bytes), (avi, 1_000 + avi));
        assert_eq!(s.reclaimable_bytes, 0);

        archive.add_all_done(&conn, "t", "F");
        let s = compute_summary(&conn, &archive.0).unwrap();
        assert_eq!(s.reclaimable_bytes, 1_000 + avi);
    }

    #[test]
    fn archive_only_trips_do_not_appear_as_reclaimable() {
        // Archive-only = timelapse exists but segments are gone. Nothing
        // to reclaim — originals are already deleted.
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        insert_trip(&conn, "archived");
        insert_done_timelapse(&conn, "archived", "8x", "F", Some(800));

        let s = compute_summary(&conn, Path::new("/nonexistent")).unwrap();
        assert!(s.reclaimable_trip_ids.is_empty());
        assert_eq!(s.reclaimable_bytes, 0);
        assert_eq!(s.timelapse_bytes, 800);
        assert_eq!(s.total_bytes, 800);
    }
}
