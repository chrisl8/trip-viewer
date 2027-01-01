//! Manual trip-merge backend. Handles the user's "join these trips into
//! one" action, including timelapse output handling.
//!
//! Two pieces of public surface:
//! - `assess_timelapse_merge` — read-only, reports per-(tier, channel)
//!   what's possible with the existing outputs (concatenate them
//!   losslessly, partial coverage, none). The frontend uses this to
//!   choose between strategies.
//! - `merge_trips` — performs the merge: rewrites segments + tags +
//!   timelapse_jobs to point at the primary trip, optionally concats
//!   matching timelapse outputs, records a directive in
//!   `manual_trip_merges` so the merge survives a folder rescan, and
//!   rebuilds the primary's `trips` row to span the union.
//!
//! Cross-camera merges aren't blocked here. ffmpeg's concat will refuse
//! mismatched codecs / resolutions / pix_fmt at encode time. The
//! assessment surfaces this pre-merge by returning the distinct set of
//! `camera_kind` values across primary + absorbed in `camera_kinds` —
//! the dialog warns when more than one is present so the user knows
//! concat will fail and they should pick `discardAll` (or split the
//! marked set).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use crate::timelapse::ffmpeg::ffmpeg_command;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::DbHandle;
use crate::error::AppError;
use crate::model::GpsPoint;
use crate::timelapse::speed_curve::CurveSegment;

// ── Public types (also serialized for IPC) ──────────────────────────

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TupleStatus {
    /// Every source trip (primary + all absorbed) has a `done` output
    /// for this (tier, channel). Concat is feasible.
    Concatenable,
    /// At least one — but not every — source has a done output. Concat
    /// would produce a coherent file only for the parts of the merged
    /// trip that have inputs; we treat this as not-concatable and
    /// require a rebuild for the merged trip to have full coverage.
    PartialOutputs,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TupleAssessment {
    pub tier: String,
    pub channel: String,
    pub status: TupleStatus,
    pub primary_has: bool,
    /// Absorbed trip IDs that have a done output for this tuple.
    pub absorbed_with_output: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelapseMergeAssessment {
    /// True if any source trip (primary or absorbed) has at least one
    /// timelapse_jobs row. When false the frontend can skip the dialog
    /// and merge silently.
    pub has_any_timelapses: bool,
    pub tuples: Vec<TupleAssessment>,
    /// Distinct `camera_kind` values across primary + absorbed, sorted.
    /// More than one entry means the merge crosses camera brands and
    /// any concat will fail at ffmpeg time on resolution / pix_fmt
    /// mismatches — the frontend surfaces a warning before the user
    /// commits.
    pub camera_kinds: Vec<String>,
    /// Tuples where an archive-only trip (no source segments left — its
    /// timelapse render IS the only remaining copy, nothing to rebuild
    /// from) would lose that render under one or both merge strategies.
    /// Non-empty means the frontend must hard-block `Merge` rather than
    /// merely warn — `merge_trips` refuses these too, so this field
    /// exists purely so the UI can catch it before the user ever clicks
    /// the button. See `ArchiveOnlyRisk::blocks_concat_strategy`.
    pub archive_only_at_risk: Vec<ArchiveOnlyRisk>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveOnlyRisk {
    pub trip_id: String,
    pub tier: String,
    pub channel: String,
    /// True when this tuple can't be losslessly concatenated (partial
    /// coverage across sources, or non-chronological inputs) — picking
    /// `ConcatWherePossible` would still drop it. False means the tuple
    /// IS concat-ready, so only `DiscardAll` is unsafe for it.
    pub blocks_concat_strategy: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TimelapseMergeStrategy {
    /// For each (tier, channel) tuple where every source has a done
    /// output, concat them losslessly into a single output for the
    /// primary. Tuples where only some sources have outputs are
    /// dropped — user can click Rebuild on the merged trip.
    ConcatWherePossible,
    /// Delete every timelapse_jobs row for primary + absorbed. Merged
    /// trip starts with no encoded outputs; user rebuilds.
    DiscardAll,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub primary_trip_id: String,
    pub absorbed_trip_ids: Vec<String>,
    /// (tier, channel) tuples that were successfully concatenated.
    pub concatenated: Vec<(String, String)>,
    /// Total `timelapse_jobs` rows removed (failed concats, partial
    /// tuples, or every row when strategy is DiscardAll).
    pub timelapse_jobs_removed: usize,
    /// Redundant on-disk files this merge left behind (concatenated
    /// sources, discarded outputs) that were swept to trash immediately
    /// after the merge committed, scoped to just this merge's trips.
    /// `None` if the sweep itself failed — the merge already succeeded
    /// by that point, so a sweep failure doesn't roll it back, but the
    /// frontend should say "run Prune manually" rather than claim
    /// nothing was left behind.
    pub pruned: Option<crate::timelapse::cleanup::PruneSummary>,
    /// Clips whose GPS couldn't be read. Saved routes were kept as they were.
    pub unreadable_clips: Vec<String>,
}

// ── Assessment ──────────────────────────────────────────────────────

#[derive(Debug)]
struct JobRow {
    trip_id: String,
    tier: String,
    channel: String,
    status: String,
    output_path: Option<String>,
    speed_curve_json: Option<String>,
    padded_count: i64,
    encoder_used: Option<String>,
    ffmpeg_version: Option<String>,
}

fn load_job_rows(
    conn: &Connection,
    trip_ids: &[String],
    archive_root: &std::path::Path,
) -> Result<Vec<JobRow>, AppError> {
    if trip_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", trip_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT trip_id, tier, channel, status, output_path, speed_curve_json,
                padded_count, encoder_used, ffmpeg_version
         FROM timelapse_jobs WHERE trip_id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(trip_ids.iter()), |r| {
        Ok(JobRow {
            trip_id: r.get(0)?,
            tier: r.get(1)?,
            channel: r.get(2)?,
            status: r.get(3)?,
            // Absolutize at the boundary so downstream merge code can
            // pass the value straight to ffmpeg / filesystem ops without
            // each callsite needing to know the storage convention.
            output_path: r
                .get::<_, Option<String>>(4)?
                .map(|p| {
                    crate::paths::from_archive_relative(&p, archive_root)
                        .to_string_lossy()
                        .into_owned()
                }),
            speed_curve_json: r.get(5)?,
            padded_count: r.get(6)?,
            encoder_used: r.get(7)?,
            ffmpeg_version: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn assess_timelapse_merge(
    db: &DbHandle,
    primary: Uuid,
    absorbed: &[Uuid],
) -> Result<TimelapseMergeAssessment, AppError> {
    let mut all_ids: Vec<String> = absorbed.iter().map(|u| u.to_string()).collect();
    all_ids.push(primary.to_string());

    let archive_root = db.archive_root().to_path_buf();
    let absorbed_strs: Vec<String> = absorbed.iter().map(|u| u.to_string()).collect();
    let (rows, camera_kinds, is_chronological, archive_only_ids) = {
        let conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        let rows = load_job_rows(&conn, &all_ids, &archive_root)?;
        let kinds = load_camera_kinds(&conn, &all_ids)?;
        let chrono =
            chronologically_sequential(&conn, &primary.to_string(), &absorbed_strs)?;
        let archive_only = load_archive_only_ids(&conn, &all_ids)?;
        (rows, kinds, chrono, archive_only)
    };

    if rows.is_empty() {
        return Ok(TimelapseMergeAssessment {
            has_any_timelapses: false,
            tuples: Vec::new(),
            camera_kinds,
            archive_only_at_risk: Vec::new(),
        });
    }

    // Group "done" rows by (tier, channel). Other statuses don't
    // contribute to concat feasibility.
    let mut tuples: HashMap<(String, String), Vec<&JobRow>> = HashMap::new();
    for row in &rows {
        if row.status == "done" && row.output_path.is_some() {
            tuples
                .entry((row.tier.clone(), row.channel.clone()))
                .or_default()
                .push(row);
        }
    }

    let primary_str = primary.to_string();
    let total_sources = absorbed.len() + 1;

    let mut out = Vec::with_capacity(tuples.len());
    for ((tier, channel), trip_rows) in tuples {
        let trip_set: HashSet<&str> =
            trip_rows.iter().map(|r| r.trip_id.as_str()).collect();
        let primary_has = trip_set.contains(primary_str.as_str());
        let absorbed_with_output: Vec<String> = absorbed
            .iter()
            .map(|u| u.to_string())
            .filter(|s| trip_set.contains(s.as_str()))
            .collect();
        let coverage = trip_set.len();
        // Concat is feasible only when every source has the tuple AND
        // the inputs' time ranges chain cleanly. Interleaving forces
        // the same "drop everything, force rebuild" outcome as partial
        // coverage — different cause, same fix (re-encode from sources
        // in chronological segment order).
        let status = if coverage == total_sources && is_chronological {
            TupleStatus::Concatenable
        } else {
            TupleStatus::PartialOutputs
        };
        out.push(TupleAssessment {
            tier,
            channel,
            status,
            primary_has,
            absorbed_with_output,
        });
    }

    // Stable order for the dialog (tier first, then channel).
    out.sort_by(|a, b| {
        a.tier.cmp(&b.tier).then_with(|| a.channel.cmp(&b.channel))
    });

    let archive_only_at_risk =
        compute_archive_only_risk(&rows, &absorbed_strs, is_chronological, &archive_only_ids);

    Ok(TimelapseMergeAssessment {
        has_any_timelapses: true,
        tuples: out,
        camera_kinds,
        archive_only_at_risk,
    })
}

/// Verify the merge inputs' on-disk time ranges form a clean
/// chronological chain — sorted by `start_time_ms`, each trip's
/// `start_time_ms` is greater than or equal to the previous trip's
/// `end_time_ms`. Returns `true` for a clean chain (concat would
/// produce a chronologically-ordered video) and `false` for any
/// interleaving (concat would jump backwards in time at the seam).
///
/// Triggered by transitively-merged primaries: after several merges
/// the primary's `end_time_ms` extends past its original window,
/// and a later absorbed trip whose own start falls inside that
/// extended span produces an out-of-order concat. The merged
/// timelapse plays the primary's content, then jumps backward to
/// the absorbed trip's earlier timestamp — visible as a
/// "teleporting car" seam in playback.
///
/// When this returns false the caller drops the concat path (no
/// rows produced, all sources marked for deletion) so the user
/// rebuilds and the new encode reads segments in time order.
fn chronologically_sequential(
    conn: &Connection,
    primary: &str,
    absorbed: &[String],
) -> Result<bool, AppError> {
    let mut all_ids = absorbed.to_vec();
    all_ids.push(primary.to_string());
    let placeholders = std::iter::repeat_n("?", all_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT start_time_ms, end_time_ms FROM trips
         WHERE id IN ({placeholders}) ORDER BY start_time_ms ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(all_ids.iter()), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut prev_end: Option<i64> = None;
    for row in rows {
        let (start, end) = row?;
        if let Some(pe) = prev_end {
            if start < pe {
                return Ok(false);
            }
        }
        prev_end = Some(end);
    }
    Ok(true)
}

/// Trips among `trip_ids` whose timelapses may be the only copy of some
/// footage, so they must not be dropped; see `compute_archive_only_risk`.
fn load_archive_only_ids(
    conn: &Connection,
    trip_ids: &[String],
) -> Result<HashSet<String>, AppError> {
    let mut out = HashSet::new();
    for id in trip_ids {
        if crate::timelapse::coverage::may_hold_only_copy(conn, id)? {
            out.insert(id.clone());
        }
    }
    Ok(out)
}

/// For every (tier, channel) tuple with at least one `done` row among
/// `rows`, report whether an archive-only trip's render for that
/// tuple would be destroyed by a merge — and by which strategy.
/// `DiscardAll` throws away every row regardless of coverage, so any
/// archive-only trip with a done row anywhere is at risk under it.
/// `ConcatWherePossible` only drops tuples that aren't concat-ready
/// (coverage gap or non-chronological inputs); a concat-ready tuple's
/// content survives, folded into the primary's merged output.
fn compute_archive_only_risk(
    rows: &[JobRow],
    absorbed: &[String],
    is_chronological: bool,
    archive_only_ids: &HashSet<String>,
) -> Vec<ArchiveOnlyRisk> {
    let mut tuples: HashMap<(String, String), Vec<&JobRow>> = HashMap::new();
    for row in rows {
        if row.status == "done" && row.output_path.is_some() {
            tuples
                .entry((row.tier.clone(), row.channel.clone()))
                .or_default()
                .push(row);
        }
    }
    let total_sources = absorbed.len() + 1;
    let mut risk = Vec::new();
    for ((tier, channel), trip_rows) in &tuples {
        let trip_set: HashSet<&str> =
            trip_rows.iter().map(|r| r.trip_id.as_str()).collect();
        let concatenable = trip_set.len() == total_sources && is_chronological;
        for trip_row in trip_rows {
            if archive_only_ids.contains(&trip_row.trip_id) {
                risk.push(ArchiveOnlyRisk {
                    trip_id: trip_row.trip_id.clone(),
                    tier: tier.clone(),
                    channel: channel.clone(),
                    blocks_concat_strategy: !concatenable,
                });
            }
        }
    }
    risk.sort_by(|a, b| {
        a.trip_id
            .cmp(&b.trip_id)
            .then_with(|| a.tier.cmp(&b.tier))
            .then_with(|| a.channel.cmp(&b.channel))
    });
    risk
}

fn load_camera_kinds(
    conn: &Connection,
    trip_ids: &[String],
) -> Result<Vec<String>, AppError> {
    if trip_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", trip_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT DISTINCT camera_kind FROM trips WHERE id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(trip_ids.iter()), |r| {
        r.get::<_, String>(0)
    })?;
    let mut kinds = Vec::new();
    for r in rows {
        kinds.push(r?);
    }
    kinds.sort();
    kinds.dedup();
    Ok(kinds)
}

// ── Merge ──────────────────────────────────────────────────────────

/// What a merge needs to know about one trip's GPS.
#[derive(PartialEq)]
struct TripGps {
    /// Clips that still have their originals.
    clips: Vec<crate::timelapse::worker::SegmentInfo>,
    /// Start and duration of clips whose originals are gone.
    missing: Vec<(i64, f64)>,
    start_ms: i64,
    /// The saved route, if it has any points.
    saved: Option<Vec<GpsPoint>>,
}

/// `None` when no trip has a saved route, so there is nothing to carry over.
fn gps_merge_sources(
    conn: &Connection,
    root: &std::path::Path,
    ids: &[String],
) -> Result<Option<Vec<TripGps>>, AppError> {
    let mut trips = Vec::new();
    for id in ids {
        let missing = conn
            .prepare(
                "SELECT start_time_ms, duration_s FROM segments
                 WHERE trip_id = ?1 AND is_tombstone = 1",
            )?
            .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        trips.push(TripGps {
            clips: crate::timelapse::worker::trip_segment_info_from_conn(conn, root, id)?,
            missing,
            start_ms: conn.query_row(
                "SELECT start_time_ms FROM trips WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )?,
            saved: crate::db::trip_gps::load(conn, id)?.filter(|points| !points.is_empty()),
        });
    }
    Ok(trips.iter().any(|t| t.saved.is_some()).then_some(trips))
}

struct MergedGps {
    points: Vec<GpsPoint>,
    /// False when part of it couldn't be read from the clips themselves.
    complete: bool,
    unreadable: Vec<String>,
}

/// Build the merged trip's route. A trip whose clips can't all be read keeps
/// its saved route whole, so a merge never loses one.
fn merge_gps(trips: &[TripGps]) -> MergedGps {
    let mut merged = MergedGps { points: vec![], complete: true, unreadable: vec![] };
    // Stretches of the merged timeline: start, duration and points.
    let mut parts: Vec<(i64, f64, Vec<GpsPoint>)> = Vec::new();
    for trip in trips {
        let gone = trip.clips.is_empty() || !trip.missing.is_empty();
        let read = if gone && trip.saved.is_some() {
            vec![] // the saved route is used whatever the clips say
        } else {
            let requests: Vec<_> = trip
                .clips
                .iter()
                .map(|clip| crate::gps::GpsRequest {
                    path: clip.master_path.clone(),
                    camera_kind: clip.camera_kind,
                })
                .collect();
            crate::gps::extract_clips(&requests)
        };
        for (clip, _) in trip.clips.iter().zip(&read).filter(|(_, r)| r.is_err()) {
            let path = std::path::Path::new(&clip.master_path);
            let name = path.file_name().unwrap_or(path.as_os_str());
            merged.unreadable.push(name.to_string_lossy().into_owned());
        }
        let all_read = !gone && read.iter().all(|r| r.is_ok());
        merged.complete &= all_read;

        match &trip.saved {
            Some(saved) if !all_read => {
                let clips = trip.clips.iter().map(|c| c.duration_s);
                let duration: f64 = clips.chain(trip.missing.iter().map(|m| m.1)).sum();
                let last = saved.last().map_or(0.0, |p| p.t_offset_s);
                parts.push((trip.start_ms, duration.max(last), saved.clone()));
            }
            _ => {
                for (clip, points) in trip.clips.iter().zip(read) {
                    parts.push((clip.start_time_ms, clip.duration_s, points.unwrap_or_default()));
                }
                parts.extend(trip.missing.iter().map(|&(start, dur)| (start, dur, vec![])));
            }
        }
    }
    parts.sort_by_key(|(start, ..)| *start);
    merged.unreadable.sort(); // names start with the date
    let mut cursor = 0.0;
    for (_, duration, points) in parts {
        crate::timelapse::worker::append_segment_points(
            &mut merged.points,
            cursor,
            duration,
            points,
        );
        cursor += duration;
    }
    merged
}

pub fn merge_trips(
    db: &DbHandle,
    primary: Uuid,
    absorbed: &[Uuid],
    strategy: TimelapseMergeStrategy,
    ffmpeg_path: Option<String>,
) -> Result<MergeReport, AppError> {
    if absorbed.is_empty() {
        return Err(AppError::Internal(
            "merge_trips called with empty absorbed list".into(),
        ));
    }
    if absorbed.contains(&primary) {
        return Err(AppError::Internal(
            "primary trip cannot also appear in absorbed list".into(),
        ));
    }

    let primary_str = primary.to_string();
    let absorbed_strs: Vec<String> =
        absorbed.iter().map(|u| u.to_string()).collect();

    // Phase 1: handle timelapse outputs (concat or delete). Done
    // outside the main DB transaction because ffmpeg invocations are
    // long-running and must not hold a write lock; the resulting row
    // mutations are applied in their own short transactions.
    let mut report = MergeReport {
        primary_trip_id: primary_str.clone(),
        absorbed_trip_ids: absorbed_strs.clone(),
        ..MergeReport::default()
    };

    let mut all_ids = absorbed_strs.clone();
    all_ids.push(primary_str.clone());

    // Snapshot job rows under a short-lived lock so we can release it
    // before invoking ffmpeg.
    let archive_root = db.archive_root().to_path_buf();
    let job_rows = {
        let conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        load_job_rows(&conn, &all_ids, &archive_root)?
    };

    let gps_inputs = {
        let conn = db.lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        gps_merge_sources(&conn, &archive_root, &all_ids)?
    };
    let merged_gps = gps_inputs.as_deref().map(merge_gps);
    if let Some(gps) = &merged_gps {
        report.unreadable_clips.clone_from(&gps.unreadable);
    }

    // Hard guard: an archive-only trip (originals already deleted) has
    // no source to rebuild from, so its timelapse render is the only
    // remaining copy. Refuse the merge outright — before any ffmpeg
    // call or DB write — if the chosen strategy would drop one of its
    // done tuples rather than concatenate it. There is no strategy
    // under which destroying that copy is acceptable.
    let (is_chronological, archive_only_ids) = {
        let conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        let chrono = chronologically_sequential(&conn, &primary_str, &absorbed_strs)?;
        let ids = load_archive_only_ids(&conn, &all_ids)?;
        (chrono, ids)
    };
    let archive_only_risk =
        compute_archive_only_risk(&job_rows, &absorbed_strs, is_chronological, &archive_only_ids);
    let unsafe_for_strategy: Vec<&ArchiveOnlyRisk> = archive_only_risk
        .iter()
        .filter(|r| match strategy {
            TimelapseMergeStrategy::DiscardAll => true,
            TimelapseMergeStrategy::ConcatWherePossible => r.blocks_concat_strategy,
        })
        .collect();
    if !unsafe_for_strategy.is_empty() {
        let names: Vec<String> = unsafe_for_strategy
            .iter()
            .map(|r| format!("{} ({}/{})", r.trip_id, r.tier, r.channel))
            .collect();
        return Err(AppError::Internal(format!(
            "merge blocked: some or all of this trip's originals are deleted, so its timelapse \
             is the only remaining copy and can't be rebuilt — merging with the chosen \
             strategy would destroy it for: {}",
            names.join(", ")
        )));
    }

    // Phase 1: plan only. Runs ffmpeg concat to produce merged MP4
    // files on disk (or stages deletes for DiscardAll) but does NOT
    // touch the DB. Files that get produced here become orphans if
    // phase 2 aborts — recoverable via the prune step, not data loss.
    let plan = plan_timelapse_strategy(
        db,
        &primary_str,
        &absorbed_strs,
        &job_rows,
        strategy,
        ffmpeg_path.as_deref(),
        is_chronological,
        &archive_only_ids,
        &mut report,
    )?;

    // Phase 2: ALL DB mutations in a single transaction so a failure
    // in any step rolls back the whole merge, including the
    // timelapse_jobs deletes/upserts from phase 1's plan. Before this
    // refactor, phase 1 committed its row deletions in its own
    // transaction; a phase 2 error then left the trip with its
    // timelapses wiped from the DB but kept on disk, with no merge
    // directive recorded — exactly the lossy state that bit us.
    {
        let mut conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if gps_merge_sources(&tx, &archive_root, &all_ids)? != gps_inputs {
            return Err(AppError::Internal("Trip changed during merge GPS extraction; retry required".into()));
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let removed_during_timelapse =
            apply_timelapse_plan_in_tx(&tx, &archive_root, &plan, now_ms)?;
        report.timelapse_jobs_removed = removed_during_timelapse;

        rewrite_trip_id_columns(&tx, &primary_str, &absorbed_strs)?;
        rebuild_primary_trip_row(&tx, &primary_str)?;
        if let Some(gps) = &merged_gps {
            // An incomplete route stays out of date, so it is read again if
            // the clips become readable.
            let version = if gps.complete { crate::gps::GPS_PARSER_VERSION } else { 0 };
            crate::db::trip_gps::upsert(&tx, &primary_str, &gps.points, version)?;
        } else {
            // An empty saved result contains no positions to lose, but the
            // changed input set must not keep it current.
            tx.execute("UPDATE trip_gps SET parser_version = 0 WHERE trip_id = ?1", params![primary_str])?;
        }
        delete_absorbed_trip_rows(&tx, &absorbed_strs)?;

        for absorbed_id in absorbed {
            crate::db::manual_trip_merges::insert_merge(
                &tx, primary, *absorbed_id, now_ms,
            )?;
        }

        tx.commit()?;
    }

    // Sweep the files this merge just made redundant — concatenated
    // sources, or discarded outputs — immediately, scoped to just this
    // merge's trips. The archive-only guard above already ran, so
    // every file here is provably safe to clear: either its content
    // survives inside primary's new merged output, or the user
    // explicitly chose to discard it for a trip that can still rebuild
    // from originals. Best-effort: the merge already committed, so a
    // sweep failure doesn't roll anything back, it just means the user
    // sees these in a later manual Prune instead.
    report.pruned =
        match crate::timelapse::cleanup::prune_orphan_timelapse_files_for_trips(
            db, &all_ids,
        ) {
            Ok(summary) => Some(summary),
            Err(e) => {
                eprintln!("[merge] post-merge orphan sweep failed (non-fatal): {e}");
                None
            }
        };

    Ok(report)
}

/// Atomicity-critical: planning runs file-production side effects
/// (ffmpeg concat invocations land MP4s under `<archive>/Timelapses/`)
/// but does NOT touch the DB. Caller applies the plan inside phase
/// 2's transaction so a phase 2 abort rolls back the row mutations
/// even though the on-disk files persist (those become prunable
/// orphans, not data loss).
///
/// The earlier design committed timelapse_jobs deletions in its own
/// transaction before phase 2 started; a phase 2 failure then left
/// the trip with its rows wiped, no merge directive recorded, and
/// orphan files on disk — the exact shape that lost the user 5
/// trips' worth of rows in a chain-merge attempt today.
pub(crate) struct TimelapseMergePlan {
    /// (trip_id, tier, channel) tuples whose timelapse_jobs row
    /// should be deleted when the plan is applied.
    rows_to_delete: Vec<(String, String, String)>,
    /// Rows that should be inserted/upserted for the merged primary.
    /// Each corresponds to a successful concat that produced an MP4
    /// at `<archive>/Timelapses/{primary}_{tier}_{channel}.mp4`.
    rows_to_upsert: Vec<UpsertJob>,
}

#[allow(clippy::too_many_arguments)]
fn plan_timelapse_strategy(
    db: &DbHandle,
    primary: &str,
    absorbed: &[String],
    job_rows: &[JobRow],
    strategy: TimelapseMergeStrategy,
    ffmpeg_path: Option<&str>,
    is_chronological: bool,
    archive_only_ids: &HashSet<String>,
    report: &mut MergeReport,
) -> Result<TimelapseMergePlan, AppError> {
    if job_rows.is_empty() {
        return Ok(TimelapseMergePlan {
            rows_to_delete: Vec::new(),
            rows_to_upsert: Vec::new(),
        });
    }

    match strategy {
        TimelapseMergeStrategy::DiscardAll => {
            // Plan a delete for every row across primary + absorbed.
            // On-disk files become orphans; the existing prune step
            // can sweep them later.
            let mut rows_to_delete: Vec<(String, String, String)> =
                Vec::with_capacity(job_rows.len());
            for row in job_rows {
                rows_to_delete.push((
                    row.trip_id.clone(),
                    row.tier.clone(),
                    row.channel.clone(),
                ));
            }
            Ok(TimelapseMergePlan {
                rows_to_delete,
                rows_to_upsert: Vec::new(),
            })
        }
        TimelapseMergeStrategy::ConcatWherePossible => {
            let ffmpeg = ffmpeg_path.ok_or_else(|| {
                AppError::Internal(
                    "ffmpeg not configured — set the path in Timelapse settings first".into(),
                )
            })?;
            plan_concat_where_possible(
                db,
                primary,
                absorbed,
                job_rows,
                ffmpeg,
                is_chronological,
                archive_only_ids,
                report,
            )
        }
    }
}

/// Apply a `TimelapseMergePlan` inside the caller's transaction.
/// Returns the number of rows deleted (the upsert count is in the
/// plan itself). Keep this in lock-step with phase 1's planner so a
/// new column added to UpsertJob always flows through.
fn apply_timelapse_plan_in_tx(
    tx: &rusqlite::Transaction<'_>,
    archive_root: &std::path::Path,
    plan: &TimelapseMergePlan,
    now_ms: i64,
) -> Result<usize, AppError> {
    let mut deleted = 0usize;
    for (trip_id, tier, channel) in &plan.rows_to_delete {
        let n = tx.execute(
            "DELETE FROM timelapse_jobs
             WHERE trip_id = ?1 AND tier = ?2 AND channel = ?3",
            params![trip_id, tier, channel],
        )?;
        deleted += n;
    }
    for j in &plan.rows_to_upsert {
        // Relativize before storing so the row survives drive
        // remounts. `concat_outputs` always lands the file under
        // `<archive_root>/Timelapses/`, so the path is in-tree.
        let stored_path = crate::paths::to_archive_relative(
            std::path::Path::new(&j.output_path),
            archive_root,
        )
        .unwrap_or_else(|_| j.output_path.clone());
        tx.execute(
            "INSERT INTO timelapse_jobs
                (trip_id, tier, channel, status, output_path,
                 ffmpeg_version, encoder_used, padded_count,
                 speed_curve_json, created_at_ms, completed_at_ms,
                 output_size_bytes)
             VALUES (?1, ?2, ?3, 'done', ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)
             ON CONFLICT(trip_id, tier, channel) DO UPDATE SET
                status = excluded.status,
                output_path = excluded.output_path,
                ffmpeg_version = excluded.ffmpeg_version,
                encoder_used = excluded.encoder_used,
                padded_count = excluded.padded_count,
                speed_curve_json = excluded.speed_curve_json,
                completed_at_ms = excluded.completed_at_ms,
                output_size_bytes = excluded.output_size_bytes",
            params![
                j.trip_id,
                j.tier,
                j.channel,
                stored_path,
                j.ffmpeg_version,
                j.encoder_used,
                j.padded_count,
                j.speed_curve_json,
                now_ms,
                j.output_size_bytes,
            ],
        )?;
    }
    Ok(deleted)
}

#[allow(clippy::too_many_arguments)]
fn plan_concat_where_possible(
    db: &DbHandle,
    primary: &str,
    absorbed: &[String],
    job_rows: &[JobRow],
    ffmpeg_path: &str,
    is_chronological: bool,
    archive_only_ids: &HashSet<String>,
    report: &mut MergeReport,
) -> Result<TimelapseMergePlan, AppError> {
    // Group done rows by (tier, channel). Non-done rows are dropped
    // entirely (no useful output to carry forward).
    let mut by_tuple: HashMap<(String, String), Vec<&JobRow>> = HashMap::new();
    let mut non_done_count = 0usize;
    for row in job_rows {
        if row.status == "done" && row.output_path.is_some() {
            by_tuple
                .entry((row.tier.clone(), row.channel.clone()))
                .or_default()
                .push(row);
        } else {
            non_done_count += 1;
        }
    }

    // ffmpeg path is supplied by the caller (per-machine setting). The
    // archive root is implicit in the DbHandle now — the per-archive DB
    // lives inside the archive, so `db.archive_root()` is the canonical
    // source of truth.
    let timelapses_dir = db.archive_root().join("Timelapses");
    let total_sources = absorbed.len() + 1;
    let mut concatenated_paths_to_keep: HashSet<String> = HashSet::new();
    let mut rows_to_delete: Vec<(String, String, String)> = Vec::new();
    let mut rows_to_upsert: Vec<UpsertJob> = Vec::new();

    // Short-circuit when the merge inputs interleave in time. Concat
    // would produce a file that jumps backwards at the seam between
    // primary and any absorbed trip whose own start falls inside
    // primary's already-extended range (common after several
    // sequential merges). Drop every (tier, channel) tuple — the
    // merged trip will have no encoded timelapses until the user
    // clicks Rebuild, which re-encodes from the source segments in
    // chronological order. (Archive-only trips can't reach this branch
    // safely — the caller's pre-flight guard already refused the merge
    // if one of them had a done tuple at stake here.)
    if !is_chronological {
        eprintln!(
            "[merge] inputs interleave in time — dropping all tuples to force rebuild \
             (concat would produce out-of-order playback at the seam)"
        );
        for ((tier, channel), trip_rows) in &by_tuple {
            for trip_row in trip_rows {
                rows_to_delete.push((
                    trip_row.trip_id.clone(),
                    tier.clone(),
                    channel.clone(),
                ));
            }
        }
        let _ = total_sources;
        let _ = non_done_count;
        let _ = concatenated_paths_to_keep;
        let _ = timelapses_dir;
        return Ok(TimelapseMergePlan {
            rows_to_delete,
            rows_to_upsert,
        });
    }

    for ((tier, channel), trip_rows) in &by_tuple {
        let trip_set: HashSet<&str> =
            trip_rows.iter().map(|r| r.trip_id.as_str()).collect();

        if trip_set.len() == total_sources {
            // Every source has it — concat is feasible.
            // Order rows by source: primary first, then absorbed in input order.
            let mut ordered: Vec<&JobRow> = Vec::with_capacity(trip_set.len());
            for trip_row in trip_rows.iter() {
                if trip_row.trip_id == primary {
                    ordered.push(trip_row);
                }
            }
            for absorbed_id in absorbed {
                if let Some(r) = trip_rows.iter().find(|r| r.trip_id == *absorbed_id) {
                    ordered.push(*r);
                }
            }

            let merged_output = timelapses_dir
                .join(format!("{primary}_{tier}_{channel}.mp4"));
            let merged_path_str = merged_output.to_string_lossy().to_string();

            match concat_outputs(ffmpeg_path, &ordered, &merged_output) {
                Ok(()) => {
                    let curve_json = merge_speed_curves(&ordered);
                    let padded_count: i64 =
                        ordered.iter().map(|r| r.padded_count).sum();
                    let encoder_used = ordered
                        .iter()
                        .find_map(|r| r.encoder_used.clone());
                    let ffmpeg_version = ordered
                        .iter()
                        .find_map(|r| r.ffmpeg_version.clone());
                    let output_size_bytes = std::fs::metadata(&merged_output)
                        .ok()
                        .map(|m| m.len() as i64);
                    rows_to_upsert.push(UpsertJob {
                        trip_id: primary.to_string(),
                        tier: tier.clone(),
                        channel: channel.clone(),
                        output_path: merged_path_str.clone(),
                        speed_curve_json: curve_json,
                        padded_count,
                        encoder_used,
                        ffmpeg_version,
                        output_size_bytes,
                    });
                    concatenated_paths_to_keep.insert(merged_path_str);
                    report.concatenated.push((tier.clone(), channel.clone()));

                    // Source rows for this tuple are replaced by the
                    // merged row above. Primary's on-disk file IS the
                    // merged output (concat_outputs renamed the temp
                    // file into the canonical primary path); absorbed
                    // files become orphans for a future cleanup sweep.
                    for trip_row in &ordered {
                        rows_to_delete.push((
                            trip_row.trip_id.clone(),
                            tier.clone(),
                            channel.clone(),
                        ));
                    }
                }
                Err(e) => {
                    // Leave rows untouched. Phase 2's
                    // rewrite_trip_id_columns dedupe step will drop
                    // absorbed rows for this tuple because primary
                    // still has its row, so the merged trip keeps
                    // primary's existing timelapse intact rather than
                    // silently losing both the file and the row.
                    //
                    // Exception: if an absorbed source here is
                    // archive-only, that dedupe-drop silently destroys
                    // its only remaining copy — the pre-flight guard in
                    // `merge_trips` couldn't have caught this because
                    // it assumed a concat-ready tuple would succeed.
                    // Fail loudly instead of losing it quietly.
                    let unsafe_absorbed: Vec<&str> = ordered
                        .iter()
                        .filter(|r| {
                            r.trip_id != primary && archive_only_ids.contains(&r.trip_id)
                        })
                        .map(|r| r.trip_id.as_str())
                        .collect();
                    if !unsafe_absorbed.is_empty() {
                        return Err(AppError::Internal(format!(
                            "merge blocked: ffmpeg concat failed for ({tier}, {channel}): \
                             {e}; an archive-only trip's only remaining render for this \
                             tuple ({}) would otherwise be silently dropped instead of \
                             concatenated",
                            unsafe_absorbed.join(", ")
                        )));
                    }
                    eprintln!(
                        "[merge] concat failed for ({tier}, {channel}): {e}; \
                         keeping primary's existing output"
                    );
                }
            }
        } else {
            // Partial coverage. Drop all rows for this tuple — the
            // merged trip will have nothing for it; the user clicks
            // Rebuild to get a fresh encode.
            for trip_row in trip_rows {
                rows_to_delete.push((
                    trip_row.trip_id.clone(),
                    tier.clone(),
                    channel.clone(),
                ));
            }
        }
        let _ = total_sources; // for IDE clarity; loop scope only.
    }

    let _ = non_done_count;
    let _ = concatenated_paths_to_keep;
    Ok(TimelapseMergePlan {
        rows_to_delete,
        rows_to_upsert,
    })
}

struct UpsertJob {
    trip_id: String,
    tier: String,
    channel: String,
    output_path: String,
    speed_curve_json: String,
    padded_count: i64,
    encoder_used: Option<String>,
    ffmpeg_version: Option<String>,
    /// Stat'd from the concat output right after ffmpeg succeeded so
    /// the row carries a real byte count. `None` only if the stat
    /// itself fails — in which case `cleanup::backfill_output_sizes`
    /// fills it in on the next launch. Without this, the merged row
    /// had `output_size_bytes = NULL` forever and the Delete-Originals
    /// dialog would (wrongly) tell the user the trip has no timelapse
    /// archive.
    output_size_bytes: Option<i64>,
}

/// Run ffmpeg's concat demuxer to splice the given input MP4s into
/// `output`. Lossless (no re-encode). The caller is responsible for
/// matching codec/resolution across inputs — concat will fail loudly if
/// they differ. Frame rates may differ (see `with_same_clock`).
fn concat_outputs(
    ffmpeg_path: &str,
    inputs: &[&JobRow],
    output: &std::path::Path,
) -> Result<(), AppError> {
    if inputs.is_empty() {
        return Err(AppError::Internal("concat called with no inputs".into()));
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // The merged output's canonical path collides with primary's
    // existing timelapse — both follow the
    // `<library_root>/Timelapses/<trip_id>_<tier>_<channel>.mp4`
    // convention and the merged trip's id IS the primary's id. Writing
    // ffmpeg's output directly to `output` would clobber an input
    // before it's read. Stage to a sibling temp file and rename into
    // place only after a successful encode; on failure or partial
    // write, primary's existing file is preserved so the row deletion
    // path can keep its existing output.
    let temp_output = {
        let stem = output
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("merged");
        output.with_file_name(format!(".{stem}.merging.mp4"))
    };
    let _ = std::fs::remove_file(&temp_output);

    // Each input must exist or concat fails fast — surface missing-file
    // errors early with a clear message.
    let mut paths = Vec::with_capacity(inputs.len());
    for row in inputs {
        let p = row.output_path.as_deref().ok_or_else(|| {
            AppError::Internal(format!(
                "input {tier}/{channel} from trip {trip} has no output_path",
                tier = row.tier,
                channel = row.channel,
                trip = row.trip_id,
            ))
        })?;
        if !std::path::Path::new(p).exists() {
            return Err(AppError::Internal(format!(
                "concat input does not exist on disk: {p}"
            )));
        }
        paths.push(PathBuf::from(p));
    }

    let mut converted = Vec::new();
    let list_path = output.with_extension("concat.txt");
    let result = with_same_clock(ffmpeg_path, paths, &temp_output, &mut converted).and_then(
        |paths| {
            // Absolute paths, single-quoted as the concat demuxer wants.
            let list: String = paths
                .iter()
                .map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\'', "'\\''")))
                .collect();
            std::fs::write(&list_path, list)?;
            let mut cmd = quiet_ffmpeg(ffmpeg_path);
            cmd.args(["-f", "concat", "-safe", "0", "-i"])
                .arg(&list_path)
                .args(["-c", "copy"])
                .arg(&temp_output);
            run_quiet(cmd, "concat")
        },
    );
    let _ = std::fs::remove_file(&list_path);
    for path in &converted {
        let _ = std::fs::remove_file(path);
    }
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp_output);
        return Err(e);
    }

    // Promote temp → final. Remove the existing primary file first so
    // rename works portably (Windows rename refuses an existing target
    // on older Rust toolchains, and explicit remove is unambiguous).
    let _ = std::fs::remove_file(output);
    std::fs::rename(&temp_output, output).map_err(|e| {
        let _ = std::fs::remove_file(&temp_output);
        AppError::Internal(format!(
            "merged output rename failed: {e}"
        ))
    })?;
    Ok(())
}

/// Give every input the same clock, copying the ones that need it next to
/// `temp_output` without re-encoding. Copies are listed in `converted` for
/// the caller to delete.
///
/// ffmpeg writes 25 fps files with 12800 ticks per second and 30 fps files
/// with 15360. Its concat demuxer reads every file with the first one's
/// clock, so everything after a switch played 1.2 times too slow, or was
/// squeezed together when switching back. Some dashcams change the interior
/// camera's frame rate from one recording to the next.
fn with_same_clock(
    ffmpeg_path: &str,
    paths: Vec<PathBuf>,
    temp_output: &std::path::Path,
    converted: &mut Vec<PathBuf>,
) -> Result<Vec<PathBuf>, AppError> {
    /// Divides evenly by all the usual frame rates, 29.97 included.
    const TICKS_PER_S: u32 = 90_000;

    let clocks: Vec<Option<u32>> = paths
        .iter()
        .map(|p| crate::metadata::mp4_probe::video_timescale(p))
        .collect();
    if clocks.iter().all(|c| *c == clocks[0]) {
        return Ok(paths);
    }
    let mut out = Vec::with_capacity(paths.len());
    for (i, (path, clock)) in paths.into_iter().zip(clocks).enumerate() {
        if clock == Some(TICKS_PER_S) {
            out.push(path);
            continue;
        }
        let copy = temp_output.with_extension(format!("{i}.mp4"));
        converted.push(copy.clone());
        let mut cmd = quiet_ffmpeg(ffmpeg_path);
        cmd.arg("-i")
            .arg(&path)
            .args(["-c", "copy", "-video_track_timescale"])
            .arg(TICKS_PER_S.to_string())
            .arg(&copy);
        run_quiet(cmd, "clock conversion")?;
        out.push(copy);
    }
    Ok(out)
}

fn quiet_ffmpeg(ffmpeg_path: &str) -> std::process::Command {
    let mut cmd = ffmpeg_command(ffmpeg_path);
    cmd.args(["-y", "-nostdin", "-hide_banner", "-loglevel", "error"]);
    cmd
}

fn run_quiet(mut cmd: std::process::Command, what: &str) -> Result<(), AppError> {
    let result = cmd
        .output()
        .map_err(|e| AppError::Internal(format!("failed to spawn ffmpeg: {e}")))?;
    if result.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&result.stderr);
    Err(AppError::Internal(format!("ffmpeg {what} failed: {stderr}")))
}

/// Concatenate the per-trip speed curves into a single curve covering
/// the merged trip's concat-time. Each successive curve is shifted by
/// the accumulated concat-end of the prior one.
fn merge_speed_curves(inputs: &[&JobRow]) -> String {
    let mut merged: Vec<CurveSegment> = Vec::new();
    let mut offset = 0.0;
    for row in inputs {
        let Some(json) = row.speed_curve_json.as_deref() else {
            continue;
        };
        let Some(parsed) =
            crate::timelapse::speed_curve::deserialize_curve(json)
        else {
            continue;
        };
        if parsed.is_empty() {
            continue;
        }
        let local_max = parsed
            .iter()
            .map(|s| s.concat_end)
            .fold(0.0_f64, f64::max);
        for s in parsed {
            merged.push(CurveSegment {
                concat_start: s.concat_start + offset,
                concat_end: s.concat_end + offset,
                rate: s.rate,
            });
        }
        offset += local_max;
    }
    crate::timelapse::speed_curve::serialize_curve(&merged)
}

pub(crate) fn rewrite_trip_id_columns(
    tx: &Connection,
    primary: &str,
    absorbed: &[String],
) -> Result<(), AppError> {
    if absorbed.is_empty() {
        return Ok(());
    }
    let placeholders = std::iter::repeat_n("?", absorbed.len())
        .collect::<Vec<_>>()
        .join(",");

    // Order matters: tags + segments first (cheap), then any leftover
    // timelapse_jobs (the strategy step usually deletes/upserts these
    // already; this catches stragglers like pending or failed rows
    // for tuples whose status was 'pending' or 'failed').
    for table in &["tags", "segments"] {
        let sql = format!(
            "UPDATE {table} SET trip_id = ? WHERE trip_id IN ({placeholders})"
        );
        let mut params_vec: Vec<&dyn rusqlite::ToSql> = vec![&primary];
        for a in absorbed {
            params_vec.push(a as &dyn rusqlite::ToSql);
        }
        tx.execute(&sql, rusqlite::params_from_iter(params_vec))?;
    }

    // Both trips may have been tagged with the same place.
    tx.execute(
        "DELETE FROM tags
         WHERE trip_id = ?1 AND segment_id IS NULL AND source = 'system'
           AND id NOT IN (SELECT MIN(id) FROM tags
                          WHERE trip_id = ?1 AND segment_id IS NULL AND source = 'system'
                          GROUP BY scan_id, name)",
        params![primary],
    )?;

    // timelapse_jobs PK is (trip_id, tier, channel); a naive UPDATE
    // could collide if the primary already has a row for the same
    // (tier, channel). Resolve by deleting the absorbed rows for
    // tuples the primary already covers, then updating the rest.
    let dedupe_sql = format!(
        "DELETE FROM timelapse_jobs
         WHERE trip_id IN ({placeholders})
           AND (tier, channel) IN
               (SELECT tier, channel FROM timelapse_jobs WHERE trip_id = ?)"
    );
    let mut dedupe_params: Vec<&dyn rusqlite::ToSql> = Vec::new();
    for a in absorbed {
        dedupe_params.push(a as &dyn rusqlite::ToSql);
    }
    dedupe_params.push(&primary);
    tx.execute(&dedupe_sql, rusqlite::params_from_iter(dedupe_params))?;

    let upd_sql = format!(
        "UPDATE timelapse_jobs SET trip_id = ? WHERE trip_id IN ({placeholders})"
    );
    let mut upd_params: Vec<&dyn rusqlite::ToSql> = vec![&primary];
    for a in absorbed {
        upd_params.push(a as &dyn rusqlite::ToSql);
    }
    tx.execute(&upd_sql, rusqlite::params_from_iter(upd_params))?;

    Ok(())
}

fn rebuild_primary_trip_row(tx: &Connection, primary: &str) -> Result<(), AppError> {
    // Recompute span from the segments now under primary. If primary
    // has no segments (rare — archive-only post-merge), leave the row
    // alone; persist_and_gc will keep it via the timelapse_jobs guard.
    let span: Option<(i64, i64)> = tx
        .query_row(
            "SELECT MIN(start_time_ms),
                    MAX(start_time_ms + CAST(duration_s * 1000 AS INTEGER))
             FROM segments WHERE trip_id = ?1",
            params![primary],
            |r| {
                let a: Option<i64> = r.get(0)?;
                let b: Option<i64> = r.get(1)?;
                Ok(a.zip(b))
            },
        )?;
    if let Some((start_ms, end_ms)) = span {
        tx.execute(
            "UPDATE trips SET start_time_ms = ?1, end_time_ms = ?2 WHERE id = ?3",
            params![start_ms, end_ms, primary],
        )?;
    }
    Ok(())
}

pub(crate) fn delete_absorbed_trip_rows(tx: &Connection, absorbed: &[String]) -> Result<(), AppError> {
    if absorbed.is_empty() {
        return Ok(());
    }
    let placeholders = std::iter::repeat_n("?", absorbed.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql =
        format!("DELETE FROM trips WHERE id IN ({placeholders})");
    tx.execute(&sql, rusqlite::params_from_iter(absorbed.iter()))?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    fn parse(s: &str) -> Uuid {
        Uuid::parse_str(s).unwrap()
    }

    /// Set up a trip with a single segment + nine done timelapse_jobs
    /// rows covering all (tier, channel) combos. Used by the
    /// atomicity test to give us something concrete to assert isn't
    /// destroyed when phase 2 fails.
    fn seed_trip_with_timelapses(db: &DbHandle, trip_id: &str, seg_id: &str) {
        let conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind,
                gps_supported, last_seen_ms)
             VALUES (?1, 0, 60000, 'wolfBox', 1, 0)",
            params![trip_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO segments (id, trip_id, start_time_ms, duration_s,
                master_path, is_event, camera_kind, gps_supported, last_seen_ms)
             VALUES (?1, ?2, 0, 60.0, ?3, 0, 'wolfbox', 1, 0)",
            params![seg_id, trip_id, format!("Videos/{trip_id}.MP4")],
        )
        .unwrap();
        for tier in ["8x", "16x", "60x"] {
            for channel in ["F", "I", "R"] {
                crate::db::timelapse_jobs::upsert_pending(
                    &conn, trip_id, tier, channel,
                )
                .unwrap();
                crate::db::timelapse_jobs::mark_done(
                    &conn,
                    trip_id,
                    tier,
                    channel,
                    &format!("Timelapses/{trip_id}_{tier}_{channel}.mp4"),
                    "7.0",
                    "hevc_nvenc",
                    0,
                    "[]",
                    Some(1_000_000),
                )
                .unwrap();
            }
        }
    }

    /// Archive-only trip: has done timelapse_jobs rows but no
    /// `segments` row, matching `load_archive_only_ids`'s definition
    /// (originals already deleted — the render is the only remaining
    /// copy).
    fn seed_archive_only_trip_with_timelapses(db: &DbHandle, trip_id: &str) {
        let conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind,
                gps_supported, last_seen_ms)
             VALUES (?1, 0, 60000, 'wolfBox', 1, 0)",
            params![trip_id],
        )
        .unwrap();
        for tier in ["8x", "16x", "60x"] {
            for channel in ["F", "I", "R"] {
                crate::db::timelapse_jobs::upsert_pending(
                    &conn, trip_id, tier, channel,
                )
                .unwrap();
                crate::db::timelapse_jobs::mark_done(
                    &conn,
                    trip_id,
                    tier,
                    channel,
                    &format!("Timelapses/{trip_id}_{tier}_{channel}.mp4"),
                    "7.0",
                    "hevc_nvenc",
                    0,
                    "[]",
                    Some(1_000_000),
                )
                .unwrap();
            }
        }
    }

    fn count_jobs(db: &DbHandle, trip_id: &str) -> i64 {
        let conn = db.lock().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM timelapse_jobs WHERE trip_id = ?1",
            params![trip_id],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Regression for the lossy phase 1 / phase 2 split that wiped
    /// 5 trips' worth of timelapse_jobs rows when an `insert_merge`
    /// call errored mid-merge. Previously phase 1 committed its row
    /// deletions in a separate transaction before phase 2 even
    /// started; a phase 2 abort left the trip with no DB rows but
    /// orphan files on disk. After the atomicity refactor, phase 1
    /// is plan-only and phase 2's transaction covers every DB
    /// mutation — so the same forced-error scenario must leave
    /// every original row intact.
    /// Joins 25, 30 and 25 fps videos, 4 s each.
    #[test]
    #[ignore = "requires TRIPVIEWER_TEST_FFMPEG"]
    fn real_ffmpeg_merges_videos_with_different_frame_rates() {
        let binary = std::env::var("TRIPVIEWER_TEST_FFMPEG").expect("set TRIPVIEWER_TEST_FFMPEG");
        let dir = tempfile::tempdir().unwrap();
        let rows: Vec<JobRow> = [25, 30, 25]
            .iter()
            .enumerate()
            .map(|(i, fps)| {
                let path = dir.path().join(format!("in{i}.mp4"));
                let mut cmd = quiet_ffmpeg(&binary);
                cmd.args(["-f", "lavfi", "-i"])
                    .arg(format!("testsrc2=size=320x180:rate={fps}:duration=4"))
                    .args(["-c:v", "libx265", "-preset", "ultrafast", "-bf", "0"])
                    .args(["-x265-params", "log-level=error"])
                    .arg(&path);
                run_quiet(cmd, "test clip").unwrap();
                JobRow {
                    trip_id: format!("t{i}"),
                    tier: "8x".into(),
                    channel: "I".into(),
                    status: "done".into(),
                    output_path: Some(path.to_string_lossy().into_owned()),
                    speed_curve_json: None,
                    padded_count: 0,
                    encoder_used: None,
                    ffmpeg_version: None,
                }
            })
            .collect();
        let output = dir.path().join("merged.mp4");
        concat_outputs(&binary, &rows.iter().collect::<Vec<_>>(), &output).unwrap();

        // Every frame must be there and none may last longer than the rest.
        let mut mp4 = mp4::read_mp4(std::fs::File::open(&output).unwrap()).unwrap();
        let (id, track) = mp4.tracks().iter().next().unwrap();
        let (id, clock, count) = (*id, f64::from(track.timescale()), track.sample_count());
        assert_eq!(count, 100 + 120 + 100);
        for n in 1..=count {
            let sample = mp4.read_sample(id, n).unwrap().unwrap();
            let length = f64::from(sample.duration) / clock;
            assert!((0.032..0.042).contains(&length), "frame {n} lasts {length} s");
        }
        // Only the inputs and the result are left.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn merge_failure_leaves_timelapse_rows_intact() {
        let db = open_in_memory().unwrap();

        // Trip A absorbs trip B already, recorded directly in the
        // manual_trip_merges table. After this, requesting
        // `merge_trips(primary=B, absorbed=[A])` will:
        //   1. plan_timelapse_strategy succeeds (Discard strategy)
        //   2. phase 2 opens tx, applies plan (would delete rows)
        //   3. phase 2 calls insert_merge(B, A) which resolves B
        //      to its root A → self-merge after resolution → Err
        //   4. tx rolls back; both A's and B's rows survive.
        let a = parse("11111111-1111-1111-1111-111111111111");
        let b = parse("22222222-2222-2222-2222-222222222222");
        seed_trip_with_timelapses(&db, &a.to_string(), "seg-a");
        seed_trip_with_timelapses(&db, &b.to_string(), "seg-b");
        {
            let conn = db.lock().unwrap();
            crate::db::manual_trip_merges::insert_merge(&conn, a, b, 1000).unwrap();
        }

        assert_eq!(count_jobs(&db, &a.to_string()), 9);
        assert_eq!(count_jobs(&db, &b.to_string()), 9);

        // Attempt the merge — must fail because B resolves to A and
        // we end up trying to merge A into itself.
        let result = merge_trips(
            &db,
            b,
            &[a],
            TimelapseMergeStrategy::DiscardAll,
            None,
        );
        assert!(
            result.is_err(),
            "expected merge to fail (self-merge after primary chain resolution)"
        );

        // The transaction must have rolled back the timelapse_jobs
        // deletions. Both trips retain their full row count.
        assert_eq!(
            count_jobs(&db, &a.to_string()),
            9,
            "A's timelapse rows must survive a rolled-back merge"
        );
        assert_eq!(
            count_jobs(&db, &b.to_string()),
            9,
            "B's timelapse rows must survive a rolled-back merge"
        );
    }

    fn insert_trip(db: &DbHandle, id: &str, start_ms: i64, end_ms: i64) {
        let conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind,
                gps_supported, last_seen_ms)
             VALUES (?1, ?2, ?3, 'wolfBox', 1, 0)",
            params![id, start_ms, end_ms],
        )
        .unwrap();
    }

    /// Direct unit test for the chronological-chain predicate. Covers
    /// the clean-chain case (each trip starts after the previous ends)
    /// and the interleaving case that bites users after multiple
    /// sequential merges extend the primary's time span.
    #[test]
    fn chronologically_sequential_detects_interleaved_ranges() {
        let db = open_in_memory().unwrap();
        // Clean chain: A (0-100), B (100-200), C (200-300).
        let a = "11111111-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let b = "22222222-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let c = "33333333-cccc-cccc-cccc-cccccccccccc";
        insert_trip(&db, a, 0, 100);
        insert_trip(&db, b, 100, 200);
        insert_trip(&db, c, 200, 300);

        let conn = db.lock().unwrap();
        assert!(
            chronologically_sequential(&conn, a, &[b.to_string(), c.to_string()])
                .unwrap(),
            "A → B → C is a clean chain"
        );
        drop(conn);

        // Interleaved: A (0-300) — covers the same span as B+C. After
        // a prior merge that extended A's end past B's and C's starts,
        // adding B/C would produce a backwards-jumping concat.
        let db2 = open_in_memory().unwrap();
        insert_trip(&db2, a, 0, 300);
        insert_trip(&db2, b, 100, 150);
        insert_trip(&db2, c, 200, 250);
        let conn = db2.lock().unwrap();
        assert!(
            !chronologically_sequential(&conn, a, &[b.to_string(), c.to_string()])
                .unwrap(),
            "A (0-300) overlapping B (100-150) and C (200-250) must be detected"
        );
    }

    /// End-to-end: a merge whose inputs interleave in time should drop
    /// all timelapse rows (forcing a Rebuild) instead of producing a
    /// concat with backwards seams. The merged trip itself succeeds —
    /// segments are re-linked and the merge directive is recorded —
    /// but it has no encoded timelapse until the user rebuilds.
    #[test]
    fn merge_with_interleaved_ranges_drops_rows_and_forces_rebuild() {
        let db = open_in_memory().unwrap();

        // A is the (extended) primary spanning 0-300; B (100-150) falls
        // entirely inside A's range. Concatting A + B would jump
        // backwards at the seam from A's end to B's start.
        let a = parse("11111111-1111-1111-1111-111111111111");
        let b = parse("22222222-2222-2222-2222-222222222222");
        seed_trip_with_timelapses(&db, &a.to_string(), "seg-a");
        seed_trip_with_timelapses(&db, &b.to_string(), "seg-b");
        // Override the trip ranges to set up the interleaving shape.
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "UPDATE trips SET start_time_ms = 0, end_time_ms = 300 WHERE id = ?1",
                params![a.to_string()],
            )
            .unwrap();
            conn.execute(
                "UPDATE trips SET start_time_ms = 100, end_time_ms = 150 WHERE id = ?1",
                params![b.to_string()],
            )
            .unwrap();
        }

        assert_eq!(count_jobs(&db, &a.to_string()), 9);
        assert_eq!(count_jobs(&db, &b.to_string()), 9);

        let report = merge_trips(
            &db,
            a,
            &[b],
            TimelapseMergeStrategy::ConcatWherePossible,
            Some("/nonexistent-ffmpeg".into()),
        )
        .expect("merge itself should succeed; just no concat is performed");

        // Concat path was skipped — no tuples got concatenated, all
        // rows for both trips were dropped to force a rebuild.
        assert!(
            report.concatenated.is_empty(),
            "no tuples should have been concatenated"
        );
        // Both trips' timelapse rows are now gone. Primary will need
        // a rebuild for the merged trip to have a playable timelapse.
        assert_eq!(count_jobs(&db, &a.to_string()), 0);
        assert_eq!(count_jobs(&db, &b.to_string()), 0);
    }

    /// `DiscardAll` never concatenates — it just deletes rows. For an
    /// archive-only trip that means destroying its only remaining copy
    /// with no way to rebuild. This must be refused outright, before
    /// any row is touched.
    #[test]
    fn merge_blocks_discard_all_when_archive_only_trip_has_render() {
        let db = open_in_memory().unwrap();
        let primary = parse("11111111-1111-1111-1111-111111111111");
        let archived = parse("33333333-3333-3333-3333-333333333333");
        seed_trip_with_timelapses(&db, &primary.to_string(), "seg-primary");
        seed_archive_only_trip_with_timelapses(&db, &archived.to_string());

        let result = merge_trips(
            &db,
            primary,
            &[archived],
            TimelapseMergeStrategy::DiscardAll,
            None,
        );
        assert!(
            result.is_err(),
            "must refuse to discard an archive-only trip's only render"
        );
        assert_eq!(
            count_jobs(&db, &archived.to_string()),
            9,
            "archive-only trip's timelapse rows must survive a refused merge"
        );
        let conn = db.lock().unwrap();
        let still_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM trips WHERE id = ?1",
                params![archived.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_exists, 1, "archive-only trip must not be deleted");
    }

    /// The same when only some of the originals are gone: the timelapse is
    /// the last copy of those.
    #[test]
    fn merge_blocks_discard_all_when_some_originals_are_deleted() {
        let db = open_in_memory().unwrap();
        let ids = ["11111111-1111-1111-1111-111111111111", "33333333-3333-3333-3333-333333333333"];
        for (id, seg) in ids.iter().zip(["seg-a", "seg-b"]) {
            seed_trip_with_timelapses(&db, id, seg);
        }
        db.lock().unwrap().execute(
            "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, is_event,
                                   camera_kind, gps_supported, last_seen_ms, is_tombstone)
             VALUES ('gone', ?1, 1, 60, '', 0, 'wolfBox', 1, 0, 1)",
            [ids[1]],
        ).unwrap();
        let merged =
            merge_trips(&db, parse(ids[0]), &[parse(ids[1])], TimelapseMergeStrategy::DiscardAll, None);
        assert!(merged.is_err());
        assert_eq!(count_jobs(&db, ids[1]), 9);
    }

    /// `ConcatWherePossible` only preserves tuples with full coverage.
    /// If the primary is missing a tuple that an archive-only trip
    /// already has rendered, that tuple can't be concatenated and
    /// would otherwise be dropped — refuse the merge instead.
    #[test]
    fn merge_blocks_concat_strategy_when_archive_only_trip_would_lose_partial_tuple() {
        let db = open_in_memory().unwrap();
        let primary = parse("11111111-1111-1111-1111-111111111111");
        let archived = parse("33333333-3333-3333-3333-333333333333");
        seed_trip_with_timelapses(&db, &primary.to_string(), "seg-primary");
        seed_archive_only_trip_with_timelapses(&db, &archived.to_string());
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "UPDATE trips SET start_time_ms = 0, end_time_ms = 60000 WHERE id = ?1",
                params![primary.to_string()],
            )
            .unwrap();
            conn.execute(
                "UPDATE trips SET start_time_ms = 60000, end_time_ms = 120000 WHERE id = ?1",
                params![archived.to_string()],
            )
            .unwrap();
            // Primary lacks coverage for one tuple the archive-only
            // trip has — that tuple has a coverage gap, not full
            // coverage, so it can't be concatenated.
            conn.execute(
                "DELETE FROM timelapse_jobs
                 WHERE trip_id = ?1 AND tier = '60x' AND channel = 'R'",
                params![primary.to_string()],
            )
            .unwrap();
        }

        let result = merge_trips(
            &db,
            primary,
            &[archived],
            TimelapseMergeStrategy::ConcatWherePossible,
            Some("/nonexistent-ffmpeg".into()),
        );
        assert!(
            result.is_err(),
            "must refuse to drop an archive-only trip's uncovered tuple"
        );
        assert_eq!(
            count_jobs(&db, &archived.to_string()),
            9,
            "archive-only trip's timelapse rows must survive a refused merge"
        );
    }

    /// Even when every tuple is fully covered and chronological (so the
    /// guard's pre-flight check judges the merge safe), the actual
    /// ffmpeg concat can still fail at runtime. If an archive-only
    /// trip's row would be silently dropped by the later dedupe step in
    /// that case, the merge must fail loudly instead of losing it.
    #[test]
    fn merge_fails_loudly_rather_than_silently_dropping_archive_only_trip_on_concat_failure() {
        let db = open_in_memory().unwrap();
        let primary = parse("11111111-1111-1111-1111-111111111111");
        let archived = parse("33333333-3333-3333-3333-333333333333");
        seed_trip_with_timelapses(&db, &primary.to_string(), "seg-primary");
        seed_archive_only_trip_with_timelapses(&db, &archived.to_string());
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "UPDATE trips SET start_time_ms = 0, end_time_ms = 60000 WHERE id = ?1",
                params![primary.to_string()],
            )
            .unwrap();
            conn.execute(
                "UPDATE trips SET start_time_ms = 60000, end_time_ms = 120000 WHERE id = ?1",
                params![archived.to_string()],
            )
            .unwrap();
        }

        // Full coverage + chronological — the pre-flight guard sees
        // this as safe. The nonexistent ffmpeg path then fails every
        // concat attempt at spawn time, exercising the runtime-failure
        // fallback rather than the pre-flight guard.
        let result = merge_trips(
            &db,
            primary,
            &[archived],
            TimelapseMergeStrategy::ConcatWherePossible,
            Some("/nonexistent-ffmpeg".into()),
        );
        assert!(
            result.is_err(),
            "a concat failure touching an archive-only trip must surface as an error"
        );
        assert_eq!(
            count_jobs(&db, &primary.to_string()),
            9,
            "primary's timelapse rows must survive a failed merge"
        );
        assert_eq!(
            count_jobs(&db, &archived.to_string()),
            9,
            "archive-only trip's timelapse rows must survive a failed merge"
        );
    }

    fn saved_positions() -> Vec<crate::model::GpsPoint> {
        vec![crate::model::GpsPoint {
            t_offset_s: 0.0,
            lat: 1.0,
            lon: 2.0,
            speed_mps: 0.0,
            heading_deg: 0.0,
            altitude_m: 0.0,
            fix_ok: true,
        }]
    }

    #[test]
    fn merge_carries_a_saved_route_over_when_its_clips_cannot_be_read() {
        for unreadable in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
            let a = parse("11111111-1111-1111-1111-111111111111");
            let b = parse("22222222-2222-2222-2222-222222222222");
            seed_trip_with_timelapses(&db, &a.to_string(), "seg-a");
            seed_trip_with_timelapses(&db, &b.to_string(), "seg-b");
            if unreadable {
                std::fs::create_dir(root.path().join("Videos")).unwrap();
                for id in [a, b] {
                    let clip = root.path().join(format!("Videos/{id}.MP4"));
                    std::fs::write(clip, b"invalid-header").unwrap();
                }
            }
            {
                let conn = db.lock().unwrap();
                conn.execute_batch(
                    "UPDATE segments SET camera_kind = 'wolfBox';
                     UPDATE segments SET start_time_ms = 100000 WHERE id = 'seg-b';",
                )
                .unwrap();
                conn.execute(
                    "UPDATE trips SET start_time_ms = 100000 WHERE id = ?1",
                    params![b.to_string()],
                )
                .unwrap();
                // Only the later trip has a route, which also has to shift.
                crate::db::trip_gps::upsert(&conn, &b.to_string(), &saved_positions(), 2).unwrap();
            }
            let report =
                merge_trips(&db, a, &[b], TimelapseMergeStrategy::DiscardAll, None).unwrap();
            assert_eq!(report.unreadable_clips, [format!("{a}.MP4"), format!("{b}.MP4")]);

            let conn = db.lock().unwrap();
            let route = crate::db::trip_gps::load(&conn, &a.to_string()).unwrap().unwrap();
            assert_eq!(route.len(), 1);
            assert_eq!((route[0].t_offset_s, route[0].lat), (60.0, 1.0));
            assert!(
                !crate::db::trip_gps::has_current(&conn, &a.to_string(), 2).unwrap(),
                "must be read again once the clips are readable"
            );
        }
    }

    #[test]
    fn merge_publishes_successfully_empty_gps_within_its_transaction() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory_with_root(root.path()).unwrap();
        let a = parse("11111111-1111-1111-1111-111111111111");
        let b = parse("22222222-2222-2222-2222-222222222222");
        seed_trip_with_timelapses(&db, &a.to_string(), "seg-a");
        seed_trip_with_timelapses(&db, &b.to_string(), "seg-b");
        std::fs::create_dir(root.path().join("Videos")).unwrap();
        for id in [a, b] {
            std::fs::write(root.path().join(format!("Videos/{id}.MP4")), b"fixture").unwrap();
        }
        {
            let conn = db.lock().unwrap();
            conn.execute("UPDATE segments SET camera_kind = 'generic'", [])
                .unwrap();
            crate::db::trip_gps::upsert(&conn, &a.to_string(), &saved_positions(), 0).unwrap();
        }
        merge_trips(&db, a, &[b], TimelapseMergeStrategy::DiscardAll, None).unwrap();
        let conn = db.lock().unwrap();
        assert!(crate::db::trip_gps::has_current(
            &conn,
            &a.to_string(),
            crate::gps::GPS_PARSER_VERSION
        )
        .unwrap());
        assert!(crate::db::trip_gps::load(&conn, &a.to_string())
            .unwrap()
            .unwrap()
            .is_empty());
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            13
        );
    }

    #[test]
    fn empty_archived_gps_does_not_block_merge_without_originals() {
        let db = open_in_memory().unwrap();
        let a = parse("11111111-1111-1111-1111-111111111111");
        let b = parse("22222222-2222-2222-2222-222222222222");
        seed_trip_with_timelapses(&db, &a.to_string(), "seg-a");
        seed_trip_with_timelapses(&db, &b.to_string(), "seg-b");
        db.lock().unwrap().execute("DELETE FROM timelapse_jobs", []).unwrap();
        crate::db::trip_gps::upsert(
            &db.lock().unwrap(),
            &a.to_string(),
            &[],
            crate::gps::GPS_PARSER_VERSION,
        )
        .unwrap();
        merge_trips(&db, a, &[b], TimelapseMergeStrategy::DiscardAll, None).unwrap();
        let conn = db.lock().unwrap();
        assert!(crate::db::trip_gps::load(&conn, &a.to_string())
            .unwrap()
            .is_some());
        assert!(!crate::db::trip_gps::has_current(
            &conn,
            &a.to_string(),
            crate::gps::GPS_PARSER_VERSION
        )
        .unwrap());
    }
    #[test]
    fn tombstone_only_trip_keeps_archive_only_merge_protection() {
        let db = open_in_memory().unwrap();
        let primary = parse("11111111-1111-1111-1111-111111111111");
        let archived = parse("22222222-2222-2222-2222-222222222222");
        seed_trip_with_timelapses(&db, &primary.to_string(), "live-segment");
        seed_trip_with_timelapses(&db, &archived.to_string(), "missing-segment");
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "UPDATE segments SET is_tombstone = 1 WHERE trip_id = ?1",
                params![archived.to_string()],
            )
            .unwrap();
            let only =
                load_archive_only_ids(&conn, &[primary.to_string(), archived.to_string()]).unwrap();
            assert!(only.contains(&archived.to_string()));
            assert!(!only.contains(&primary.to_string()));
        }
        let assessment = assess_timelapse_merge(&db, primary, &[archived]).unwrap();
        assert!(!assessment.archive_only_at_risk.is_empty());
        assert!(merge_trips(
            &db,
            primary,
            &[archived],
            TimelapseMergeStrategy::DiscardAll,
            None
        )
        .is_err());
        assert_eq!(count_jobs(&db, &archived.to_string()), 9);
    }

}
