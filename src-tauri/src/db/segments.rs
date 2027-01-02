use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection};
use uuid::Uuid;

use crate::db::trip_changes;
use crate::error::AppError;
use crate::model::{Segment, Trip};
use crate::paths;
use crate::scan::naming::CameraKind;

/// Thin DB-row view of a segment. Carries exactly the fields the scan
/// worker needs to hand to each `Scan::run`, without the channel list or
/// other frontend-facing data.
#[derive(Debug, Clone)]
#[allow(dead_code)] // fields consumed by Tasks 7-9 scan implementations
pub struct SegmentRecord {
    pub id: String,
    pub trip_id: String,
    pub master_path: String,
    pub is_event: bool,
    pub camera_kind: CameraKind,
    pub gps_supported: bool,
    pub duration_s: f64,
    /// True when the row is a tombstone (originals deleted but trip's
    /// timelapse archive remains). Tombstones have no scannable file
    /// and must be excluded from scan work and coverage tallies.
    pub is_tombstone: bool,
}

fn camera_kind_from_str(s: &str) -> CameraKind {
    match s {
        "wolfBox" => CameraKind::WolfBox,
        "thinkware" => CameraKind::Thinkware,
        "miltona" => CameraKind::Miltona,
        // Older fork libraries stored 70mai as "seventyMai". Read it as the
        // same camera so their archived trips still decode GPS; writes use "mai70".
        "mai70" | "seventyMai" => CameraKind::Mai70,
        "viofo" => CameraKind::Viofo,
        "gm" => CameraKind::Gm,
        _ => CameraKind::Generic,
    }
}

pub(super) fn camera_kind_to_str(kind: CameraKind) -> &'static str {
    match kind {
        CameraKind::WolfBox => "wolfBox",
        CameraKind::Thinkware => "thinkware",
        CameraKind::Miltona => "miltona",
        CameraKind::Mai70 => "mai70",
        CameraKind::Viofo => "viofo",
        CameraKind::Gm => "gm",
        CameraKind::Generic => "generic",
    }
}

pub fn all_segments(
    conn: &Connection,
    archive_root: &Path,
) -> Result<Vec<SegmentRecord>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, trip_id, master_path, is_event, camera_kind, gps_supported, duration_s, is_tombstone
         FROM segments ORDER BY start_time_ms",
    )?;
    let rows = stmt.query_map([], |r| {
        let kind_str: String = r.get("camera_kind")?;
        let stored_path: String = r.get("master_path")?;
        Ok(SegmentRecord {
            id: r.get("id")?,
            trip_id: r.get("trip_id")?,
            master_path: absolutize_stored(&stored_path, archive_root),
            is_event: r.get::<_, i64>("is_event")? != 0,
            camera_kind: camera_kind_from_str(&kind_str),
            gps_supported: r.get::<_, i64>("gps_supported")? != 0,
            duration_s: r.get("duration_s")?,
            is_tombstone: r.get::<_, i64>("is_tombstone")? != 0,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Convert a stored `master_path` value back into an absolute path on
/// the current machine. Forgiving: tombstones store the empty string
/// (passed through), legacy rows from before cross-OS portability
/// stored absolute paths (returned as-is so the user's existing data
/// keeps working until the data migration relativizes it). New writes
/// always store relative + forward-slash paths.
fn absolutize_stored(stored: &str, archive_root: &Path) -> String {
    if stored.is_empty() {
        return String::new();
    }
    let p = Path::new(stored);
    if p.is_absolute() {
        stored.to_string()
    } else {
        paths::from_archive_relative(stored, archive_root)
            .to_string_lossy()
            .into_owned()
    }
}

/// Convert an in-memory absolute path into the storage form for
/// `master_path`: archive-relative with forward-slash separators.
/// Falls back to the original string if the path doesn't live under
/// the archive root — happens during scans of folders outside the
/// active archive, which we accept rather than reject so the scanner
/// stays usable while PR 3 wires up explicit archive switching.
pub(super) fn relativize_for_storage(absolute: &str, archive_root: &Path) -> String {
    if absolute.is_empty() {
        return String::new();
    }
    match paths::to_archive_relative(Path::new(absolute), archive_root) {
        Ok(rel) => rel,
        Err(_) => absolute.to_string(),
    }
}

pub fn upsert_segment(
    conn: &Connection,
    seg: &Segment,
    trip_id: &str,
    now_ms: i64,
    archive_root: &Path,
) -> Result<(), AppError> {
    let absolute = seg
        .channels
        .first()
        .map(|c| c.file_path.as_str())
        .unwrap_or("");
    let master_path = relativize_for_storage(absolute, archive_root);
    // Don't overwrite a previously-known size_bytes with NULL when
    // the current scan failed to stat the files — keeps the
    // library-wide totals stable across transient stat hiccups.
    //
    // is_tombstone is force-cleared on upsert: a scan path that's
    // re-discovering a segment's master file means the originals are
    // back, so the row is no longer a tombstone. (`scan_folder` only
    // hands us non-tombstone segments — tombstones have no file to
    // walk in the first place.)
    conn.execute(
        "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, is_event, camera_kind, gps_supported, last_seen_ms, size_bytes, is_tombstone)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)
         ON CONFLICT(id) DO UPDATE SET
            trip_id = excluded.trip_id,
            start_time_ms = excluded.start_time_ms,
            duration_s = excluded.duration_s,
            master_path = excluded.master_path,
            is_event = excluded.is_event,
            camera_kind = excluded.camera_kind,
            gps_supported = excluded.gps_supported,
            last_seen_ms = excluded.last_seen_ms,
            size_bytes = COALESCE(excluded.size_bytes, segments.size_bytes),
            is_tombstone = 0",
        params![
            seg.id.to_string(),
            trip_id,
            seg.start_time.and_utc().timestamp_millis(),
            seg.duration_s,
            master_path,
            seg.is_event as i32,
            camera_kind_to_str(seg.camera_kind),
            seg.gps_supported as i32,
            now_ms,
            seg.size_bytes.map(|n| n as i64),
        ],
    )?;
    Ok(())
}

pub fn upsert_trip(conn: &Connection, trip: &Trip, now_ms: i64) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind, gps_supported, last_seen_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
            start_time_ms = excluded.start_time_ms,
            end_time_ms = excluded.end_time_ms,
            camera_kind = excluded.camera_kind,
            gps_supported = excluded.gps_supported,
            last_seen_ms = excluded.last_seen_ms",
        params![
            trip.id.to_string(),
            trip.start_time.and_utc().timestamp_millis(),
            trip.end_time.and_utc().timestamp_millis(),
            camera_kind_to_str(trip.camera_kind),
            trip.gps_supported as i32,
            now_ms,
        ],
    )?;
    Ok(())
}

/// Load every tombstone segment row for the given trip IDs, returned
/// as `Segment` objects with `channels: []`. The frontend interleaves
/// these into each trip's segments by `start_time` so the timeline can
/// render hatched gaps where originals used to be. Time bounds and
/// camera metadata come straight from the row; nothing is read from disk.
pub fn load_tombstones_for_trips(
    conn: &Connection,
    trip_ids: &[String],
) -> Result<HashMap<String, Vec<Segment>>, AppError> {
    let mut out: HashMap<String, Vec<Segment>> = HashMap::new();
    if trip_ids.is_empty() {
        return Ok(out);
    }
    let placeholders = std::iter::repeat_n("?", trip_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT id, trip_id, start_time_ms, duration_s, is_event,
                camera_kind, gps_supported, size_bytes
         FROM segments
         WHERE is_tombstone = 1 AND trip_id IN ({placeholders})
         ORDER BY start_time_ms"
    );
    let params_iter = rusqlite::params_from_iter(trip_ids.iter());
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_iter, |r| {
        let id_str: String = r.get(0)?;
        let trip_id: String = r.get(1)?;
        let start_ms: i64 = r.get(2)?;
        let duration_s: f64 = r.get(3)?;
        let is_event: i64 = r.get(4)?;
        let kind_str: String = r.get(5)?;
        let gps_supported: i64 = r.get(6)?;
        let size_bytes: Option<i64> = r.get(7)?;
        Ok((
            id_str,
            trip_id,
            start_ms,
            duration_s,
            is_event != 0,
            kind_str,
            gps_supported != 0,
            size_bytes,
        ))
    })?;
    for row in rows {
        let (id_str, trip_id, start_ms, duration_s, is_event, kind_str, gps_supported, size_bytes) =
            row?;
        let id = uuid::Uuid::parse_str(&id_str)
            .map_err(|e| AppError::Internal(format!("invalid segment uuid {id_str}: {e}")))?;
        let start_time = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(start_ms)
            .ok_or_else(|| AppError::Internal(format!("invalid start_time_ms {start_ms}")))?
            .naive_utc();
        out.entry(trip_id).or_default().push(Segment {
            id,
            start_time,
            duration_s,
            is_event,
            channels: Vec::new(),
            camera_kind: camera_kind_from_str(&kind_str),
            gps_supported,
            size_bytes: size_bytes.map(|n| n as u64),
            is_tombstone: true,
        });
    }
    Ok(out)
}

/// Load every trip from the DB that has at least one timelapse_jobs row
/// but currently has no live segments. Tombstones only describe deleted
/// originals and do not hide an archive-only trip. These are trips where
/// the source MP4s have been deleted but the trip's pre-rendered
/// timelapse(s) remain. Returned with `archive_only = true` and an empty
/// `segments` vec so the frontend can interleave them with the scanned
/// trip list and still drive playback through the tier path.
pub fn list_archive_only_trips(conn: &Connection) -> Result<Vec<Trip>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.start_time_ms, t.end_time_ms, t.camera_kind, t.gps_supported
         FROM trips t
         WHERE EXISTS (SELECT 1 FROM timelapse_jobs j WHERE j.trip_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM segments s WHERE s.trip_id = t.id AND s.is_tombstone = 0)
         ORDER BY t.start_time_ms",
    )?;
    let rows = stmt.query_map([], |r| {
        let id_str: String = r.get("id")?;
        let start_ms: i64 = r.get("start_time_ms")?;
        let end_ms: i64 = r.get("end_time_ms")?;
        let kind_str: String = r.get("camera_kind")?;
        let gps_supported: i64 = r.get("gps_supported")?;
        Ok((id_str, start_ms, end_ms, kind_str, gps_supported))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_str, start_ms, end_ms, kind_str, gps_supported) = row?;
        let id = uuid::Uuid::parse_str(&id_str)
            .map_err(|e| AppError::Internal(format!("invalid trip uuid {id_str}: {e}")))?;
        let start_time = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(start_ms)
            .ok_or_else(|| AppError::Internal(format!("invalid start_time_ms {start_ms}")))?
            .naive_utc();
        let end_time = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(end_ms)
            .ok_or_else(|| AppError::Internal(format!("invalid end_time_ms {end_ms}")))?
            .naive_utc();
        out.push(Trip {
            id,
            start_time,
            end_time,
            segments: Vec::new(),
            camera_kind: camera_kind_from_str(&kind_str),
            gps_supported: gps_supported != 0,
            archive_only: true,
        });
    }
    Ok(out)
}

/// Upsert all trips and their segments in a single transaction, then
/// delete any segment/trip rows whose `last_seen_ms` predates the given
/// scan start. Cascades by deleting orphaned tags for those segments/trips.
///
/// Trips referenced by any `timelapse_jobs` row (regardless of status)
/// are protected from GC even when their segments are gone — the
/// timelapse pre-render is treated as a long-term archive of the trip,
/// so the trip row must survive to keep the timelapse discoverable in
/// the UI. See `memory/project_timelapse_as_archive.md` for the design
/// intent.
/// Apply user-recorded trip merges to a freshly-grouped trip list.
/// `merges` maps absorbed_trip_id → primary_trip_id. Trips whose id
/// matches an absorbed key are relabeled to the primary; trips that
/// now share an id are coalesced (segments concatenated and sorted by
/// time, end_time stretched to span the union, camera_kind /
/// gps_supported inherited from the earliest constituent).
///
/// Returns a new `Vec<Trip>` rather than mutating in place because the
/// caller passes an immutable slice; the cost is one shallow clone per
/// trip, which is negligible (segment vectors aren't recursively
/// cloned by `Trip: Clone` — they move into the result).
pub(crate) fn apply_merges_to_trips(
    trips: &[Trip],
    merges: &HashMap<String, String>,
) -> Result<Vec<Trip>, AppError> {
    if merges.is_empty() {
        return Ok(trips.to_vec());
    }

    // Group by effective id (relabeled if absorbed).
    let mut groups: HashMap<String, Vec<Trip>> = HashMap::new();
    for trip in trips {
        let natural = trip.id.to_string();
        let effective = merges.get(&natural).cloned().unwrap_or(natural);
        groups.entry(effective).or_default().push(trip.clone());
    }

    let mut out: Vec<Trip> = Vec::with_capacity(groups.len());
    for (effective_id_str, mut bucket) in groups {
        let effective_id = Uuid::parse_str(&effective_id_str).map_err(|e| {
            AppError::Internal(format!(
                "manual_trip_merges contained non-UUID primary_trip_id {effective_id_str}: {e}"
            ))
        })?;

        // Earliest start wins (its segments come first; its
        // camera_kind / gps_supported flags are inherited).
        bucket.sort_by_key(|t| t.start_time);
        let mut base = bucket.remove(0);
        base.id = effective_id;
        for t in bucket {
            base.segments.extend(t.segments);
            if t.end_time > base.end_time {
                base.end_time = t.end_time;
            }
            // archive_only flag: if any constituent was archive-only
            // we'd lose the segment-bearing one's data, so OR is
            // wrong. Only mark archive_only if every constituent was;
            // since we extend segments, the merged trip is
            // archive_only iff all segments lists are empty (rare
            // post-merge). Recompute from segments below.
        }
        base.archive_only = base.segments.is_empty();
        base.segments.sort_by_key(|s| s.start_time);
        out.push(base);
    }

    out.sort_by_key(|t| t.start_time);
    Ok(out)
}

// Compare the actual segment inputs, not scan timestamps or trip ids (a trip
// keeps its id when clips are appended). Paths here are already archive-relative.
#[derive(Debug, PartialEq)]
struct GpsMember {
    id: String,
    master_path: String,
    start_time_ms: i64,
    duration_s: f64,
    camera_kind: String,
    gps_supported: bool,
    tombstone: bool,
}

type GpsMembership = Vec<GpsMember>;

/// The clips of trips with a saved route or a finished timelapse, which both
/// depend on knowing them even when their files are gone.
fn gps_memberships(conn: &Connection) -> Result<HashMap<String, GpsMembership>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT s.trip_id, s.id, s.master_path, s.start_time_ms, s.duration_s,
                s.camera_kind, s.is_tombstone, s.gps_supported
         FROM segments s
         WHERE s.trip_id IN (SELECT trip_id FROM trip_gps)
            OR s.trip_id IN (SELECT trip_id FROM timelapse_jobs WHERE status = 'done')
         ORDER BY s.start_time_ms, s.id",
    )?;
    let mut out: HashMap<String, GpsMembership> = HashMap::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            GpsMember {
                id: r.get(1)?,
                master_path: r.get(2)?,
                start_time_ms: r.get(3)?,
                duration_s: r.get(4)?,
                camera_kind: r.get(5)?,
                tombstone: r.get::<_, i64>(6)? != 0,
                gps_supported: r.get::<_, i64>(7)? != 0,
            },
        ))
    })?;
    for row in rows {
        let (trip, member) = row?;
        out.entry(trip).or_default().push(member);
    }
    Ok(out)
}

fn gps_sources_available(members: &[GpsMember], root: &Path) -> bool {
    !members.is_empty()
        && members.iter().all(|member| {
            !member.master_path.is_empty()
                && paths::from_archive_relative(&member.master_path, root).is_file()
        })
}

/// Persist `trips` with merge directives applied, GC stale rows, and
/// return the coalesced trip list the caller should hand to the frontend.
///
/// Returning the coalesced view is load-bearing: without it, scan_folder
/// would render the natural (unmerged) grouping to the UI while the DB
/// has the merge applied — the merged trip's primary keeps its segments
/// and timelapse_jobs while the natural absorbed trips appear as empty
/// of timelapses on the next folder reopen.
pub fn persist_and_gc(
    conn: &mut Connection,
    trips: &[Trip],
    scan_started_ms: i64,
    archive_root: &Path,
) -> Result<Vec<Trip>, AppError> {
    let tx = conn.transaction()?;
    trip_changes::stand_in_for_forgotten(&tx, trips)?;
    let previous_gps_members = gps_memberships(&tx)?;
    let mut before = trip_changes::Before::load(&tx)?;
    before.find_joined(&tx, trips, archive_root)?;
    trip_changes::keep_ids(&tx, &before, trips, scan_started_ms)?;

    // Apply user merges before persisting. A merge directive says
    // "fold absorbed_trip_id into primary_trip_id"; we relabel and
    // coalesce the natural groups so every downstream upsert sees the
    // user's view of the world. Without this, the next rescan would
    // re-split any merged trips back to their natural form.
    let merges = crate::db::manual_trip_merges::list_merges(&tx)?;
    let coalesced = apply_merges_to_trips(trips, &merges)?;

    for trip in &coalesced {
        upsert_trip(&tx, trip, scan_started_ms)?;
        for seg in &trip.segments {
            upsert_segment(&tx, seg, &trip.id.to_string(), scan_started_ms, archive_root)?;
        }
    }

    let absorbed = trip_changes::absorb_joined_trips(&tx, &before, &coalesced)?;

    // Path-derived ids change after a move. Recognize only an unambiguous
    // replacement in this scan, so the old row does not become a ghost.
    let scanned_ids: std::collections::HashSet<_> = coalesced
        .iter()
        .flat_map(|trip| trip.segments.iter().map(|seg| seg.id.to_string()))
        .collect();
    let scanned_members = gps_memberships(&tx)?;
    let mut relocated = HashMap::new();
    for (trip_id, before) in &previous_gps_members {
        let Some(after) = scanned_members.get(trip_id) else {
            continue;
        };
        for old in before {
            if old.master_path.is_empty()
                || gps_sources_available(std::slice::from_ref(old), archive_root)
            {
                continue;
            }
            let same_recording = |other: &&GpsMember| {
                other.start_time_ms == old.start_time_ms
                    && other.camera_kind == old.camera_kind
                    && other.duration_s == old.duration_s
            };
            let replacements: Vec<_> = after
                .iter()
                .filter(same_recording)
                .filter(|new| new.id != old.id && scanned_ids.contains(&new.id))
                .collect();
            if replacements.len() == 1
                && before.iter().filter(same_recording).count() == 1
                && gps_sources_available(std::slice::from_ref(replacements[0]), archive_root)
            {
                relocated.insert(old.id.clone(), replacements[0].id.clone());
            }
        }
    }
    for (old, new) in &relocated {
        tx.execute(
            "UPDATE tags SET segment_id = ?1 WHERE segment_id = ?2",
            params![new, old],
        )?;
        tx.execute(
            "UPDATE OR IGNORE scan_runs SET segment_id = ?1 WHERE segment_id = ?2",
            params![new, old],
        )?;
        // Also remove ghosts left by an earlier scan of the moved file.
        tx.execute(
            "UPDATE segments SET is_tombstone = 0 WHERE id = ?1",
            params![old],
        )?;
    }

    // Keep evidence of missing originals while a saved route or timelapse
    // still needs them. Otherwise a timelapse could look like something that
    // can be made again from the clips that are left, and GC could forget a
    // source between invalidation and refresh, making a partial input set look
    // complete. Scanning a restored file clears its tombstone through
    // upsert_segment.
    for members in previous_gps_members.values() {
        for member in members {
            if relocated.contains_key(&member.id)
                || member.tombstone
                || gps_sources_available(std::slice::from_ref(member), archive_root)
            {
                continue;
            }
            // The file is gone, so it no longer counts towards library size.
            tx.execute(
                "UPDATE segments SET is_tombstone = 1, size_bytes = NULL
                 WHERE id = ?1 AND last_seen_ms < ?2",
                params![member.id, scan_started_ms],
            )?;
        }
    }

    before.hand_over_tags(&tx)?;

    // GC: delete tags first (no FK cascade in sqlite without explicit pragma
    // on each connection), then segments, then trips. Trips referenced by
    // any timelapse_jobs or trip_gps row are kept (and their trip-level
    // tags with them).
    //
    // Tombstones (`is_tombstone = 1`) are excluded from the segments GC
    // clause: they have no master file for the scan to touch, so their
    // `last_seen_ms` is permanently stale by definition. They live until
    // the trip is fully deleted or the user re-imports footage that
    // re-binds the row (upsert clears the flag).
    tx.execute(
        "DELETE FROM tags WHERE segment_id IN (
            SELECT id FROM segments
            WHERE last_seen_ms < ?1 AND is_tombstone = 0
         )
            OR trip_id IN (
                SELECT id FROM trips
                WHERE last_seen_ms < ?1
                  AND id NOT IN (SELECT trip_id FROM timelapse_jobs)
                  AND id NOT IN (SELECT trip_id FROM trip_gps)
            )",
        params![scan_started_ms],
    )?;
    tx.execute(
        "DELETE FROM scan_runs WHERE segment_id IN (
            SELECT id FROM segments
            WHERE last_seen_ms < ?1 AND is_tombstone = 0
         )",
        params![scan_started_ms],
    )?;
    tx.execute(
        "DELETE FROM segments WHERE last_seen_ms < ?1 AND is_tombstone = 0",
        params![scan_started_ms],
    )?;
    tx.execute(
        "DELETE FROM trips
         WHERE last_seen_ms < ?1
           AND id NOT IN (SELECT trip_id FROM timelapse_jobs)
           AND id NOT IN (SELECT trip_id FROM trip_gps)",
        params![scan_started_ms],
    )?;

    let current_gps_members = gps_memberships(&tx)?;
    for (trip_id, before) in &previous_gps_members {
        let Some(after) = current_gps_members.get(trip_id) else {
            continue;
        };
        if before != after
            && before.iter().all(|member| {
                gps_sources_available(std::slice::from_ref(member), archive_root)
                    || relocated.contains_key(&member.id)
                    || (member.tombstone
                        && after.iter().any(|restored| {
                            restored.id == member.id && !restored.tombstone
                        }))
            })
            && gps_sources_available(after, archive_root)
        {
            // Retain the old points until a complete refresh succeeds. Loss
            // of originals is not an invitation to replace the saved route.
            tx.execute(
                "UPDATE trip_gps SET parser_version = 0 WHERE trip_id = ?1",
                params![trip_id],
            )?;
        }
    }
    trip_changes::realign(&tx, &before, absorbed)?;
    tx.commit()?;
    Ok(coalesced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::model::{derive_segment_id, derive_trip_id, Channel, Segment, Trip};
    use crate::scan::naming::CameraKind;
    use chrono::NaiveDate;

    /// The archive_root that `open_in_memory()` ships with. Test segment
    /// paths fall *outside* this root on purpose — `relativize_for_storage`
    /// gracefully degrades to storing the original string, so tests
    /// assert on absolute-path round-trips just as before.
    fn test_archive_root() -> std::path::PathBuf {
        std::path::PathBuf::from("/tmp/tripviewer-test-archive")
    }

    fn sample_segment(master_path: &str, seconds: i64) -> Segment {
        let base = NaiveDate::from_ymd_opt(2025, 1, 1)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let start_time = base + chrono::Duration::seconds(seconds);
        let id = derive_segment_id(master_path, start_time);
        Segment {
            id,
            start_time,
            duration_s: 60.0,
            is_event: false,
            channels: vec![Channel {
                label: "Front".into(),
                file_path: master_path.into(),
                width: None,
                height: None,
                fps_num: None,
                fps_den: None,
                codec: None,
                has_gpmd_track: false,
            }],
            camera_kind: CameraKind::WolfBox,
            gps_supported: true,
            size_bytes: None,
            is_tombstone: false,
        }
    }

    fn sample_trip(segments: Vec<Segment>) -> Trip {
        let start = segments.first().unwrap().start_time;
        let end = segments.last().unwrap().start_time;
        let camera_kind = segments[0].camera_kind;
        let gps_supported = segments[0].gps_supported;
        Trip {
            id: derive_trip_id(segments[0].id),
            start_time: start,
            end_time: end,
            segments,
            camera_kind,
            gps_supported,
            archive_only: false,
        }
    }

    #[test]
    fn upsert_is_idempotent() {
        let db = open_in_memory().unwrap();
        let seg = sample_segment("C:/vids/a.mp4", 0);
        let trip = sample_trip(vec![seg.clone()]);

        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, std::slice::from_ref(&trip), 1_000, &test_archive_root()).unwrap();
        }
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip], 2_000, &test_archive_root()).unwrap();
        }

        let conn = db.lock().unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM trips", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn size_bytes_round_trips_and_does_not_clobber_with_null() {
        // First write carries a real size; second write (e.g. a scan
        // that failed to stat the file) leaves size_bytes=None and must
        // NOT overwrite the previously-known value with NULL — that's
        // the COALESCE in upsert_segment's ON CONFLICT.
        let db = open_in_memory().unwrap();
        let mut seg = sample_segment("C:/vids/a.mp4", 0);
        seg.size_bytes = Some(12_345_678);
        let trip = sample_trip(vec![seg.clone()]);

        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, std::slice::from_ref(&trip), 1_000, &test_archive_root()).unwrap();
        }

        // Verify the size persisted.
        {
            let conn = db.lock().unwrap();
            let stored: Option<i64> = conn
                .query_row(
                    "SELECT size_bytes FROM segments WHERE id = ?1",
                    params![seg.id.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(stored, Some(12_345_678));
        }

        // Re-persist with size_bytes = None — must NOT clobber.
        let mut seg_unstat = seg.clone();
        seg_unstat.size_bytes = None;
        let trip_unstat = sample_trip(vec![seg_unstat]);
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip_unstat], 2_000, &test_archive_root()).unwrap();
        }
        {
            let conn = db.lock().unwrap();
            let stored: Option<i64> = conn
                .query_row(
                    "SELECT size_bytes FROM segments WHERE id = ?1",
                    params![seg.id.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                stored,
                Some(12_345_678),
                "a None-sized re-upsert must preserve the previously-known size",
            );
        }
    }

    #[test]
    fn gc_removes_segments_not_seen_in_latest_scan() {
        let db = open_in_memory().unwrap();
        let seg_a = sample_segment("C:/vids/a.mp4", 0);
        let seg_b = sample_segment("C:/vids/b.mp4", 60);
        let trip = sample_trip(vec![seg_a.clone(), seg_b.clone()]);

        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, std::slice::from_ref(&trip), 1_000, &test_archive_root()).unwrap();
        }

        // Second scan sees only seg_a. seg_b should be gc'd.
        let trip2 = sample_trip(vec![seg_a]);
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip2], 2_000, &test_archive_root()).unwrap();
        }

        let conn = db.lock().unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn trip_with_timelapse_job_survives_gc_when_segments_vanish() {
        let db = open_in_memory().unwrap();
        let seg = sample_segment("C:/vids/a.mp4", 0);
        let trip = sample_trip(vec![seg]);
        let trip_id = trip.id.to_string();

        // First scan persists the trip + segment.
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip], 1_000, &test_archive_root()).unwrap();
        }

        // Simulate a completed timelapse encode: insert a row in
        // timelapse_jobs for this trip. This is what protects the trip
        // from GC after the source segments are gone.
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "INSERT INTO timelapse_jobs
                    (trip_id, tier, channel, status, output_path, created_at_ms, completed_at_ms)
                 VALUES (?1, '8x', 'F', 'done', '/tl/8x_F.mp4', 1500, 1500)",
                params![trip_id],
            )
            .unwrap();
        }

        // Second scan sees no trips at all (e.g. SD card removed or
        // user pointed scan at a different folder). Without the
        // timelapse-jobs guard, the trip would be GC'd.
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[], 2_000, &test_archive_root()).unwrap();
        }

        let conn = db.lock().unwrap();
        // The clip's file is gone, but the timelapse may show it.
        let tombstones: i64 = conn
            .query_row("SELECT COUNT(*) FROM segments WHERE is_tombstone = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tombstones, 1);
        // Trip survives because of the timelapse job.
        let trips: i64 = conn
            .query_row("SELECT COUNT(*) FROM trips", [], |r| r.get(0))
            .unwrap();
        assert_eq!(trips, 1, "trip with timelapse_jobs row must survive GC");
        // Timelapse job row untouched.
        let jobs: i64 = conn
            .query_row("SELECT COUNT(*) FROM timelapse_jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(jobs, 1);
    }

    #[test]
    fn tombstone_segments_survive_gc() {
        // A tombstone has no master file for the scan to touch, so its
        // last_seen_ms is permanently stale. The GC clause must skip
        // tombstones — otherwise the next folder scan would silently
        // delete them and the partial-archive timeline would collapse.
        let db = open_in_memory().unwrap();
        let seg_real = sample_segment("C:/vids/a.mp4", 0);
        let seg_tomb = sample_segment("C:/vids/b.mp4", 60);
        let trip = sample_trip(vec![seg_real.clone(), seg_tomb.clone()]);

        // First scan persists both.
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip], 1_000, &test_archive_root()).unwrap();
            // Mark seg_tomb as a tombstone (in real life delete_segments_to_trash
            // does this; here we simulate it directly).
            conn.execute(
                "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = ?1",
                params![seg_tomb.id.to_string()],
            )
            .unwrap();
            // Add a timelapse_jobs row so the trip is genuinely
            // partial-archive (the only time tombstones are created).
            let trip_id = derive_trip_id(seg_real.id);
            conn.execute(
                "INSERT INTO timelapse_jobs
                    (trip_id, tier, channel, status, output_path, created_at_ms, completed_at_ms)
                 VALUES (?1, '8x', 'F', 'done', '/tl/8x_F.mp4', 1500, 1500)",
                params![trip_id.to_string()],
            )
            .unwrap();
        }

        // Second scan sees only seg_real (the tombstone has no file).
        // Without the is_tombstone guard, the GC would delete the
        // tombstone row alongside any genuinely vanished segment.
        let trip2 = sample_trip(vec![seg_real]);
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip2], 2_000, &test_archive_root()).unwrap();
        }

        let conn = db.lock().unwrap();
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 2, "tombstone must survive the post-scan GC");
        let tomb_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM segments WHERE is_tombstone = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tomb_count, 1);
    }

    #[test]
    fn upsert_clears_is_tombstone_when_originals_return() {
        // Edge case: user re-imports the original files for a tombstoned
        // segment. The UUIDv5 derivation makes the seg id stable across
        // (path, start_time), so the upsert lands on the existing
        // tombstone row. The flag must clear so the row plays as a
        // normal segment again.
        let db = open_in_memory().unwrap();
        let seg = sample_segment("C:/vids/a.mp4", 0);
        let trip = sample_trip(vec![seg.clone()]);

        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, std::slice::from_ref(&trip), 1_000, &test_archive_root()).unwrap();
            conn.execute(
                "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = ?1",
                params![seg.id.to_string()],
            )
            .unwrap();
        }

        // Re-scan with the file present again.
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip], 2_000, &test_archive_root()).unwrap();
        }

        let conn = db.lock().unwrap();
        let (is_tomb, path): (i64, String) = conn
            .query_row(
                "SELECT is_tombstone, master_path FROM segments WHERE id = ?1",
                params![seg.id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(is_tomb, 0, "re-imported segment must lose tombstone flag");
        assert_eq!(path, "C:/vids/a.mp4", "master_path restored from re-scan");
    }

    #[test]
    fn load_tombstones_returns_only_tombstones_for_requested_trips() {
        let db = open_in_memory().unwrap();
        let seg_real = sample_segment("C:/vids/a.mp4", 0);
        let seg_tomb = sample_segment("C:/vids/b.mp4", 60);
        let trip = sample_trip(vec![seg_real.clone(), seg_tomb.clone()]);
        let trip_id = trip.id.to_string();

        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip], 1_000, &test_archive_root()).unwrap();
            conn.execute(
                "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = ?1",
                params![seg_tomb.id.to_string()],
            )
            .unwrap();
        }

        let conn = db.lock().unwrap();
        let map = load_tombstones_for_trips(&conn, std::slice::from_ref(&trip_id)).unwrap();
        let entries = map.get(&trip_id).expect("trip should have a bucket");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, seg_tomb.id);
        assert!(entries[0].is_tombstone);
        assert!(entries[0].channels.is_empty());
    }

    #[test]
    fn trip_without_timelapse_job_is_gcd_when_segments_vanish() {
        let db = open_in_memory().unwrap();
        let seg = sample_segment("C:/vids/a.mp4", 0);
        let trip = sample_trip(vec![seg]);

        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip], 1_000, &test_archive_root()).unwrap();
        }
        // Second scan sees no trips, no archive — trip should be GC'd
        // exactly as before.
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[], 2_000, &test_archive_root()).unwrap();
        }

        let conn = db.lock().unwrap();
        let trips: i64 = conn
            .query_row("SELECT COUNT(*) FROM trips", [], |r| r.get(0))
            .unwrap();
        assert_eq!(trips, 0);
    }

    // ── apply_merges_to_trips ────────────────────────────────────────

    #[test]
    fn apply_merges_noop_when_map_empty() {
        let s = sample_segment("C:/vids/a.mp4", 0);
        let trip = sample_trip(vec![s]);
        let trip_id = trip.id;
        let merges = HashMap::new();
        let out = apply_merges_to_trips(&[trip], &merges).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, trip_id);
    }

    #[test]
    fn apply_merges_folds_absorbed_into_primary() {
        let seg_a = sample_segment("C:/vids/a.mp4", 0);
        let seg_b = sample_segment("C:/vids/b.mp4", 600);
        let trip_a = sample_trip(vec![seg_a]);
        let trip_b = sample_trip(vec![seg_b]);
        let primary = trip_a.id;
        let absorbed = trip_b.id;

        let mut merges = HashMap::new();
        merges.insert(absorbed.to_string(), primary.to_string());

        let out = apply_merges_to_trips(&[trip_a, trip_b], &merges).unwrap();
        assert_eq!(out.len(), 1, "two trips should fold into one");
        assert_eq!(out[0].id, primary);
        assert_eq!(out[0].segments.len(), 2);
        // Earliest-first ordering preserved across the merge.
        assert!(out[0].segments[0].start_time < out[0].segments[1].start_time);
    }

    #[test]
    fn apply_merges_coalesces_three_into_one() {
        let seg_a = sample_segment("C:/vids/a.mp4", 0);
        let seg_b = sample_segment("C:/vids/b.mp4", 600);
        let seg_c = sample_segment("C:/vids/c.mp4", 1200);
        let trip_a = sample_trip(vec![seg_a]);
        let trip_b = sample_trip(vec![seg_b]);
        let trip_c = sample_trip(vec![seg_c]);
        let primary = trip_a.id;

        let mut merges = HashMap::new();
        merges.insert(trip_b.id.to_string(), primary.to_string());
        merges.insert(trip_c.id.to_string(), primary.to_string());

        let out = apply_merges_to_trips(&[trip_a, trip_b, trip_c], &merges).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, primary);
        assert_eq!(out[0].segments.len(), 3);
    }

    #[test]
    fn apply_merges_skips_orphaned_directives() {
        // Merge directive references a primary that doesn't exist in
        // the natural groups — common after a first-segment deletion
        // wiped out the primary's natural form. The absorbed trip
        // gets relabeled to the orphan primary id; nothing crashes.
        let seg_a = sample_segment("C:/vids/a.mp4", 0);
        let trip_a = sample_trip(vec![seg_a]);
        let absorbed = trip_a.id;
        let orphan_primary = Uuid::from_bytes([0xFF; 16]);

        let mut merges = HashMap::new();
        merges.insert(absorbed.to_string(), orphan_primary.to_string());

        let out = apply_merges_to_trips(&[trip_a], &merges).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].id, orphan_primary,
            "absorbed trip should be relabeled even when primary isn't in the natural set",
        );
    }

    #[test]
    fn apply_merges_persists_across_persist_and_gc() {
        // End-to-end: insert a merge directive, then run persist_and_gc.
        // The segments should land under the primary trip ID.
        let db = open_in_memory().unwrap();
        let seg_a = sample_segment("C:/vids/a.mp4", 0);
        let seg_b = sample_segment("C:/vids/b.mp4", 600);
        let trip_a = sample_trip(vec![seg_a]);
        let trip_b = sample_trip(vec![seg_b]);
        let primary = trip_a.id;
        let absorbed = trip_b.id;

        {
            let conn = db.lock().unwrap();
            crate::db::manual_trip_merges::insert_merge(
                &conn, primary, absorbed, 500,
            )
            .unwrap();
        }
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip_a, trip_b], 1_000, &test_archive_root()).unwrap();
        }
        let conn = db.lock().unwrap();
        let n_trips: i64 = conn
            .query_row("SELECT COUNT(*) FROM trips", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n_trips, 1, "absorbed trip's row must not be persisted");
        let n_segs_under_primary: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM segments WHERE trip_id = ?1",
                params![primary.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            n_segs_under_primary, 2,
            "both segments should now live under the primary trip",
        );
    }

    #[test]
    fn persist_and_gc_returns_merged_trips_for_caller() {
        // The frontend renders whatever scan_folder returns. If
        // persist_and_gc applied the merge to the DB but the natural
        // (unmerged) trips were handed back, the next folder reopen
        // would show three separate trips while their timelapse_jobs
        // sit under the merged primary's id. Lock the contract here.
        let db = open_in_memory().unwrap();
        let seg_a = sample_segment("C:/vids/a.mp4", 0);
        let seg_b = sample_segment("C:/vids/b.mp4", 600);
        let trip_a = sample_trip(vec![seg_a]);
        let trip_b = sample_trip(vec![seg_b]);
        let primary = trip_a.id;
        let absorbed = trip_b.id;

        {
            let conn = db.lock().unwrap();
            crate::db::manual_trip_merges::insert_merge(
                &conn, primary, absorbed, 500,
            )
            .unwrap();
        }
        let returned = {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip_a, trip_b], 1_000, &test_archive_root()).unwrap()
        };

        assert_eq!(returned.len(), 1, "two natural trips should fold into one");
        assert_eq!(returned[0].id, primary);
        assert_eq!(returned[0].segments.len(), 2);
    }

    #[test]
    fn gps_cache_is_invalidated_by_membership_not_scan_time() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut trip = sample_trip(vec![sample_segment(first.to_str().unwrap(), 0)]);
        let id = trip.id.to_string();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 2000, root.path()).unwrap();
        assert!(
            crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        trip.segments
            .push(sample_segment(second.to_str().unwrap(), 60));
        persist_and_gc(&mut conn, &[trip.clone()], 3000, root.path()).unwrap();
        assert_eq!(trip.id.to_string(), id);
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        assert!(crate::db::trip_gps::load(&conn, &id).unwrap().is_some());
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            13
        );
    }

    #[test]
    fn clips_that_turn_out_to_have_gps_refresh_the_saved_track() {
        // Before U3000 Pro GPS was supported, its trips were saved as empty.
        let root = tempfile::tempdir().unwrap();
        let clip = root.path().join("clip.mp4");
        std::fs::write(&clip, b"fixture").unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut trip = sample_trip(vec![sample_segment(clip.to_str().unwrap(), 0)]);
        trip.segments[0].gps_supported = false;
        let id = trip.id.to_string();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        trip.segments[0].gps_supported = true;
        persist_and_gc(&mut conn, &[trip], 2000, root.path()).unwrap();
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
    }

    #[test]
    fn gps_cache_survives_removed_originals_on_rescan() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut trip = sample_trip(vec![
            sample_segment(first.to_str().unwrap(), 0),
            sample_segment(second.to_str().unwrap(), 60),
        ]);
        let id = trip.id.to_string();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        std::fs::remove_file(second).unwrap();
        trip.segments.pop();
        persist_and_gc(&mut conn, &[trip], 2000, root.path()).unwrap();
        assert!(
            crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
    }

    #[test]
    fn pending_gps_refresh_retains_missing_sources_across_rescan_and_restart() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        let mut trip = sample_trip(vec![sample_segment(first.to_str().unwrap(), 0)]);
        let id = trip.id.to_string();
        {
            let db = crate::db::open(root.path()).unwrap();
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
            crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
            trip.segments
                .push(sample_segment(second.to_str().unwrap(), 60));
            persist_and_gc(&mut conn, &[trip.clone()], 2000, root.path()).unwrap();
            assert!(
                !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION)
                    .unwrap()
            );
            std::fs::remove_file(&second).unwrap();
            trip.segments.pop();
            persist_and_gc(&mut conn, &[trip.clone()], 3000, root.path()).unwrap();
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM segments WHERE trip_id = ?1 AND is_tombstone = 1",
                    [&id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
        }
        let db = crate::db::open(root.path()).unwrap();
        // If GC had forgotten the second source, the fixture's invalid MP4
        // would be read here. A tombstone makes this return the saved route.
        assert!(crate::timelapse::worker::load_or_extract_trip_gps(&db, &id)
            .unwrap()
            .is_empty());
        std::fs::remove_file(&first).unwrap();
        {
            let mut conn = db.lock().unwrap();
            persist_and_gc(&mut conn, &[], 4000, root.path()).unwrap();
            assert!(crate::db::trip_gps::load(&conn, &id).unwrap().is_some());
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM segments WHERE trip_id = ?1",
                    [&id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                2
            );
        }
        // Restoring both originals rebinds the tombstones, allowing a full
        // refresh without requiring any new schema or stored checkpoint.
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        trip.segments
            .push(sample_segment(second.to_str().unwrap(), 60));
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip], 5000, root.path()).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM segments WHERE is_tombstone = 1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            13
        );
    }

    #[test]
    fn restored_original_invalidates_saved_gps_when_new_clips_are_added() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        std::fs::write(&first, b"fixture").unwrap();
        let mut trip = sample_trip(vec![sample_segment(first.to_str().unwrap(), 0)]);
        let id = trip.id.to_string();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        std::fs::remove_file(&first).unwrap();
        persist_and_gc(&mut conn, &[], 2000, root.path()).unwrap();
        assert!(
            crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        trip.segments
            .push(sample_segment(second.to_str().unwrap(), 60));
        persist_and_gc(&mut conn, &[trip], 3000, root.path()).unwrap();
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
    }

    #[test]
    fn gps_membership_tracks_removal_reorder_and_manual_merge() {
        let root = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["first.mp4", "second.mp4", "third.mp4"]
            .iter()
            .map(|name| root.path().join(name))
            .collect();
        for path in &paths {
            std::fs::write(path, b"fixture").unwrap();
        }
        let mut trip = sample_trip(vec![
            sample_segment(paths[0].to_str().unwrap(), 0),
            sample_segment(paths[1].to_str().unwrap(), 60),
        ]);
        let id = trip.id.to_string();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        trip.segments.pop();
        persist_and_gc(&mut conn, &[trip.clone()], 2000, root.path()).unwrap();
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        trip.segments[0].start_time += chrono::Duration::seconds(1);
        persist_and_gc(&mut conn, &[trip.clone()], 3000, root.path()).unwrap();
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        let other = sample_trip(vec![sample_segment(paths[2].to_str().unwrap(), 600)]);
        crate::db::manual_trip_merges::insert_merge(&conn, trip.id, other.id, 3500).unwrap();
        let merged = persist_and_gc(&mut conn, &[trip, other], 4000, root.path()).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].segments.len(), 2);
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        assert!(crate::db::trip_gps::load(&conn, &id).unwrap().is_some());
    }

    #[test]
    fn reimport_after_explicit_original_deletion_invalidates_added_clips() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        let mut trip = sample_trip(vec![sample_segment(first.to_str().unwrap(), 0)]);
        let id = trip.id.to_string();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        conn.execute("UPDATE segments SET master_path = '', is_tombstone = 1", [])
            .unwrap();
        trip.segments
            .push(sample_segment(second.to_str().unwrap(), 60));
        persist_and_gc(&mut conn, &[trip], 2000, root.path()).unwrap();
        assert!(
            !crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap()
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            13
        );
    }
    #[test]
    fn moved_clip_replaces_its_old_row_without_losing_tags_or_saved_gps() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        std::fs::write(&first, b"fixture").unwrap();
        std::fs::write(&second, b"fixture").unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut trip = sample_trip(vec![
            sample_segment(first.to_str().unwrap(), 0),
            sample_segment(second.to_str().unwrap(), 60),
        ]);
        let id = trip.id.to_string();
        let old_id = trip.segments[1].id.to_string();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        conn.execute(
            "INSERT INTO tags (segment_id, name, category, source, created_ms)
            VALUES (?1, 'saved note', 'manual', 'user', 0)",
            params![old_id],
        )
        .unwrap();
        let folder = root.path().join("moved");
        std::fs::create_dir(&folder).unwrap();
        let moved = folder.join("renamed.mp4");
        std::fs::rename(second, &moved).unwrap();
        trip.segments[1] = sample_segment(moved.to_str().unwrap(), 60);
        let new_id = trip.segments[1].id.to_string();
        persist_and_gc(&mut conn, &[trip.clone()], 2000, root.path()).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM segments WHERE is_tombstone = 1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT segment_id FROM tags WHERE name = 'saved note'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            new_id
        );
        assert!(!crate::db::trip_gps::has_current(&conn, &id, crate::gps::GPS_PARSER_VERSION).unwrap());
        assert!(crate::db::trip_gps::load(&conn, &id).unwrap().is_some());
        persist_and_gc(&mut conn, &[trip], 3000, root.path()).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn ambiguous_replacements_do_not_discard_the_missing_source() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old.mp4");
        std::fs::write(&old, b"fixture").unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut trip = sample_trip(vec![sample_segment(old.to_str().unwrap(), 0)]);
        let id = trip.id.to_string();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, &[trip.clone()], 1000, root.path()).unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        std::fs::remove_file(old).unwrap();
        trip.segments.clear();
        for name in ["copy-a.mp4", "copy-b.mp4"] {
            let path = root.path().join(name);
            std::fs::write(&path, b"fixture").unwrap();
            trip.segments
                .push(sample_segment(path.to_str().unwrap(), 0));
        }
        persist_and_gc(&mut conn, &[trip], 2000, root.path()).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM segments WHERE is_tombstone = 1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert!(crate::db::trip_gps::load(&conn, &id).unwrap().is_some());
    }

    #[test]
    fn externally_deleted_originals_leave_timelapses_visible_as_archive_only() {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("front.mp4");
        std::fs::write(&original, b"fixture").unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let mut trip = sample_trip(vec![sample_segment(original.to_str().unwrap(), 0)]);
        trip.segments[0].size_bytes = Some(7);
        let id = trip.id.to_string();
        let mut conn = db.lock().unwrap();
        persist_and_gc(&mut conn, std::slice::from_ref(&trip), 1000, root.path()).unwrap();
        conn.execute(
            "INSERT INTO timelapse_jobs
            (trip_id, tier, channel, status, output_path, created_at_ms)
            VALUES (?1, '8x', 'F', 'done', 'Timelapses/saved.mp4', 0)",
            params![id],
        )
        .unwrap();
        crate::db::trip_gps::upsert(&conn, &id, &[], crate::gps::GPS_PARSER_VERSION).unwrap();
        assert!(list_archive_only_trips(&conn).unwrap().is_empty());

        std::fs::remove_file(&original).unwrap();
        persist_and_gc(&mut conn, &[], 2000, root.path()).unwrap();
        let archived = list_archive_only_trips(&conn).unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id.to_string(), id);
        assert!(archived[0].archive_only);
        let size: Option<i64> = conn
            .query_row("SELECT size_bytes FROM segments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(size, None, "a missing file must not count as used space");
        assert!(archived[0].segments.is_empty());
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM segments WHERE trip_id = ?1
            AND is_tombstone = 1",
                params![id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT output_path FROM timelapse_jobs WHERE trip_id = ?1",
                params![id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "Timelapses/saved.mp4"
        );
        assert!(crate::db::trip_gps::load(&conn, &id).unwrap().is_some());
        persist_and_gc(&mut conn, &[], 3000, root.path()).unwrap();
        assert_eq!(list_archive_only_trips(&conn).unwrap().len(), 1);

        std::fs::write(original, b"fixture").unwrap();
        persist_and_gc(&mut conn, &[trip], 4000, root.path()).unwrap();
        assert!(list_archive_only_trips(&conn).unwrap().is_empty());
    }

    // Guard both directions: old data must load, and new writes must use the
    // identifier the current frontend understands.
    #[test]
    fn reads_legacy_seventy_mai_camera_kind() {
        assert_eq!(camera_kind_from_str("seventyMai"), CameraKind::Mai70);
        assert_eq!(camera_kind_to_str(camera_kind_from_str("seventyMai")), "mai70");
        let kind: CameraKind = serde_json::from_str("\"seventyMai\"").unwrap();
        assert_eq!(kind, CameraKind::Mai70);
        assert_eq!(serde_json::to_string(&kind).unwrap(), "\"mai70\"");
    }
}
