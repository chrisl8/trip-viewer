//! Keeps what belongs to a trip when its clips change.
//!
//! A trip's id comes from its first clip. When earlier clips turn up, for
//! example because only a drive's events were imported at first and the rest
//! later, the same trip gets a new id. Clips that fill the gaps can also join
//! several trips into one. Left alone, the tags would be deleted, and the
//! timelapses and saved route would stay behind on an entry without clips. The
//! same happens when a trip's first clip is deleted. So:
//!
//! 0. `hand_on_ids`: when the first clip goes, the next one stands for the trip.
//! 1. `keep_ids`: a trip that only gained earlier clips keeps its old id.
//! 2. `absorb_joined_trips`: a trip that became part of another hands over its
//!    tags, route and, if the other has none, its timelapses.
//! 3. `realign`: timelapses and routes count seconds from the start of the
//!    trip, so they are moved to where their footage is now.
//!
//! Two clips can also turn out to be two cameras' files of one recording.
//! `find_joined` and `hand_over_tags` keep what belonged to the second one.
//!
//! Nothing is thrown away that couldn't be made again from clips that are
//! still in the library. If that isn't certain, the old entry stays.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::db::timelapse_jobs::STATUS_DONE;
use crate::error::AppError;
use crate::model::{derive_segment_id, derive_trip_id, GpsPoint, Segment, Trip};
use crate::timelapse::speed_curve::{deserialize_curve, serialize_curve, CurveSegment};

/// Slack when comparing summed durations, for rounding.
const TOLERANCE_S: f64 = 0.1;

/// How much shorter than the clip it joined one camera's file can be and still
/// count as the whole recording.
const JOINED_SLACK_S: f64 = 1.0;

#[derive(Debug, Clone, PartialEq)]
struct Clip {
    id: String,
    duration_s: f64,
    tombstone: bool,
}

/// Each trip's clips in playing order, with those whose originals are gone.
type Clips = HashMap<String, Vec<Clip>>;

fn load_clips(conn: &Connection) -> Result<Clips, AppError> {
    let mut stmt = conn.prepare(
        "SELECT trip_id, id, duration_s, is_tombstone FROM segments
         ORDER BY start_time_ms, master_path, id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, Clip { id: r.get(1)?, duration_s: r.get(2)?, tombstone: r.get(3)? }))
    })?;
    let mut out = Clips::new();
    for row in rows {
        let (trip, clip) = row?;
        out.entry(trip).or_default().push(clip);
    }
    Ok(out)
}

/// The library as it was before the scan is saved.
pub(super) struct Before {
    clips: Clips,
    trip_of: HashMap<String, String>,
    /// Clips that are now another clip's extra cameras, and that clip.
    joined: HashMap<String, String>,
}

impl Before {
    pub fn load(conn: &Connection) -> Result<Self, AppError> {
        let clips = load_clips(conn)?;
        let trip_of = clips
            .iter()
            .flat_map(|(trip, clips)| clips.iter().map(|c| (c.id.clone(), trip.clone())))
            .collect();
        Ok(Self { clips, trip_of, joined: HashMap::new() })
    }

    /// Finds the clips that the scan shows as part of another one. Must run
    /// before the scan is saved.
    pub fn find_joined(
        &mut self,
        conn: &Connection,
        trips: &[Trip],
        archive_root: &Path,
    ) -> Result<(), AppError> {
        let segments = || trips.iter().flat_map(|t| &t.segments);
        let scanned: HashSet<String> = segments().map(|s| s.id.to_string()).collect();
        let mut stmt =
            conn.prepare("SELECT id, master_path FROM segments WHERE is_tombstone = 0")?;
        let gone: HashMap<String, String> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(0)?)))?
            .filter(|row| !matches!(row, Ok((_, id)) if scanned.contains(id)))
            .collect::<Result<_, _>>()?;
        if gone.is_empty() {
            return Ok(());
        }
        for segment in segments() {
            for channel in &segment.channels {
                let path = super::segments::relativize_for_storage(&channel.file_path, archive_root);
                if let Some(id) = gone.get(&path) {
                    self.joined.insert(id.clone(), segment.id.to_string());
                }
            }
        }
        Ok(())
    }

    /// Gives the joined clips' own tags to the clip they are part of now. Not
    /// those from analyzing one camera's file: they may not be true for both.
    /// Must run before stale rows are deleted.
    pub fn hand_over_tags(&self, conn: &Connection) -> Result<(), AppError> {
        for (old, new) in &self.joined {
            conn.execute(
                "UPDATE tags SET segment_id = ?1
                 WHERE segment_id = ?2 AND source = 'user'
                   AND name NOT IN (SELECT name FROM tags
                                    WHERE segment_id = ?1 AND source = 'user')",
                params![new, old],
            )?;
        }
        Ok(())
    }

    /// Trips whose first clip, the one that gave them their id, is now in `trip`.
    fn trips_starting_in(&self, trip: &Trip) -> Vec<String> {
        trip.segments
            .iter()
            .filter_map(|s| {
                let id = derive_trip_id(s.id).to_string();
                (self.trip_of.get(&s.id.to_string()) == Some(&id)).then_some(id)
            })
            .collect()
    }
}

/// Removes a clip whose files are gone. If its trip has a finished timelapse,
/// which may show it, an empty row stays as a tombstone: it keeps the
/// timelapse from being dropped as if it could be made again, and in line with
/// the other clips. Returns whether it stayed. Call `before_removing` first.
pub(crate) fn remove_clip(conn: &Connection, clip_id: &str) -> Result<bool, AppError> {
    let stays = conn.execute(
        "UPDATE segments SET is_tombstone = 1, master_path = '', size_bytes = NULL
         WHERE id = ?1 AND trip_id IN (SELECT trip_id FROM timelapse_jobs WHERE status = ?2)",
        params![clip_id, STATUS_DONE],
    )? > 0;
    if !stays {
        conn.execute("DELETE FROM segments WHERE id = ?1", [clip_id])?;
    }
    Ok(stays)
}

/// The id of a tombstone that stands for clips we know nothing about.
fn unknown_id(camera_kind: &str, start_ms: i64) -> Option<String> {
    let start = chrono::DateTime::from_timestamp_millis(start_ms)?.naive_utc();
    Some(derive_segment_id(&format!("unknown clips: {camera_kind}"), start).to_string())
}

fn insert_unknown(
    conn: &Connection,
    (trip, camera_kind): (&str, &str),
    start_ms: i64,
    duration_s: f64,
) -> Result<(), AppError> {
    let Some(id) = unknown_id(camera_kind, start_ms).filter(|_| duration_s > TOLERANCE_S) else {
        return Ok(());
    };
    conn.execute(
        "INSERT OR IGNORE INTO segments (id, trip_id, start_time_ms, duration_s, master_path,
                                         is_event, camera_kind, last_seen_ms, is_tombstone)
         VALUES (?1, ?2, ?3, ?4, '', 0, ?5, 0, 1)",
        params![id, trip, start_ms, duration_s, camera_kind],
    )?;
    Ok(())
}

/// Versions up to 0.10.2 forgot a trip's clips when its last original was
/// deleted. Give a trip that only has timelapses one tombstone for all of them,
/// so that clips which join it later can't be taken for what they show. If the
/// scan found some of those clips again, the tombstone makes room for them.
/// Must run before `Before::load`.
pub(super) fn stand_in_for_forgotten(
    conn: &Connection,
    scanned: &[Trip],
) -> Result<(), AppError> {
    let forgotten: Vec<(String, String, i64, i64)> = conn
        .prepare(
            "SELECT id, camera_kind, start_time_ms, end_time_ms FROM trips t
             WHERE EXISTS (SELECT 1 FROM timelapse_jobs j WHERE j.trip_id = t.id AND j.status = ?1)
               AND NOT EXISTS (SELECT 1 FROM segments s WHERE s.trip_id = t.id)",
        )?
        .query_map([STATUS_DONE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (trip, kind, start_ms, end_ms) in &forgotten {
        let shown = conn
            .prepare("SELECT speed_curve_json FROM timelapse_jobs WHERE trip_id = ?1 AND status = ?2")?
            .query_map([trip.as_str(), STATUS_DONE], |r| r.get::<_, Option<String>>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .filter_map(|json| Some(deserialize_curve(json.as_deref()?)?.last()?.concat_end))
            .fold(0.0, f64::max);
        let length = if shown > 0.0 { shown } else { (end_ms - start_ms) as f64 / 1000.0 };
        insert_unknown(conn, (trip, kind), *start_ms, length)?;
    }

    let unknown: Vec<(String, String, String, i64, f64)> = conn
        .prepare(
            "SELECT id, trip_id, camera_kind, start_time_ms, duration_s
             FROM segments WHERE is_tombstone = 1 AND master_path = ''",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    let found: HashSet<String> = scanned
        .iter()
        .flat_map(|t| &t.segments)
        .map(|clip| derive_trip_id(clip.id).to_string())
        .collect();
    for (id, trip, kind, start_ms, duration_s) in unknown {
        if unknown_id(&kind, start_ms).as_ref() != Some(&id) {
            continue;
        }
        // The trip got its id from a clip that is still gone. That one may be
        // what the timelapses show, and not the clips that are back.
        if !found.contains(&trip) {
            continue;
        }
        let end_ms = start_ms + (duration_s * 1000.0) as i64;
        let starts_at = |clip: &Segment| clip.start_time.and_utc().timestamp_millis();
        let mut back: Vec<&Segment> = scanned
            .iter()
            .flat_map(|t| &t.segments)
            .filter(|c| super::segments::camera_kind_to_str(c.camera_kind) == kind)
            .filter(|c| (start_ms..end_ms).contains(&starts_at(c)))
            .collect();
        if back.is_empty() {
            continue;
        }
        back.sort_by_key(|c| c.start_time);
        conn.execute("DELETE FROM segments WHERE id = ?1", [&id])?;
        let mut from = start_ms;
        for clip in back {
            let at = starts_at(clip);
            insert_unknown(conn, (&trip, &kind), from, (at - from) as f64 / 1000.0)?;
            // As if its row had never been lost. The scan then revives it.
            conn.execute(
                "INSERT OR IGNORE INTO segments (id, trip_id, start_time_ms, duration_s, master_path,
                                                 is_event, camera_kind, last_seen_ms, is_tombstone)
                 VALUES (?1, ?2, ?3, ?4, '', ?5, ?6, 0, 1)",
                params![clip.id.to_string(), trip, at, clip.duration_s, clip.is_event, kind],
            )?;
            from = from.max(at + (clip.duration_s * 1000.0) as i64);
        }
        insert_unknown(conn, (&trip, &kind), from, (end_ms - from) as f64 / 1000.0)?;
    }
    Ok(())
}

/// Call before removing the rows of these clips, in the same transaction. Their
/// files are already gone, so a problem here is only logged.
pub(crate) fn before_removing(conn: &Connection, clip_ids: &[String]) {
    let gone: HashSet<&str> = clip_ids.iter().map(String::as_str).collect();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let done = load_clips(conn).and_then(|clips| {
        let here: HashSet<&str> =
            clips.values().flatten().filter(|c| !c.tombstone).map(|c| c.id.as_str()).collect();
        hand_on_ids(conn, &clips, |id| here.contains(id) && !gone.contains(id), now_ms)
    });
    if let Err(e) = done {
        eprintln!("[trips] the rest of a trip may get a new id: {e}");
    }
}

/// A drive's first clip gives its trip the id, or says which trip it was
/// merged into by hand. If that clip goes, let the next one that stays say
/// the same. Otherwise the rest would become a new trip at the next scan, and
/// leave its timelapses, route and merges behind.
fn hand_on_ids(
    conn: &Connection,
    clips: &Clips,
    stays: impl Fn(&str) -> bool,
    now_ms: i64,
) -> Result<(), AppError> {
    let mut merges = crate::db::manual_trip_merges::list_merges(conn)?;
    for (trip, clips) in clips {
        for (i, clip) in clips.iter().enumerate() {
            let Some(own) = own_trip_id(&clip.id) else { continue };
            let speaks = own == *trip || merges.get(&own) == Some(trip);
            if !speaks || stays(&clip.id) {
                continue;
            }
            let next = clips[i + 1..].iter().find(|c| stays(&c.id));
            let Some(next) = next.and_then(|c| own_trip_id(&c.id)) else { continue };
            if next == *trip || merges.get(&next) == Some(trip) {
                continue;
            }
            // A tombstone did this when its clip went, except in versions that
            // didn't know how. By now, the next clip can be from a trip that
            // has only just joined. Don't bring along what was merged into it.
            if clip.tombstone && merges.values().any(|primary| *primary == next) {
                continue;
            }
            crate::db::manual_trip_merges::insert_merge(conn, parse(trip)?, parse(&next)?, now_ms)?;
            merges.insert(next, trip.clone());
        }
    }
    Ok(())
}

fn parse(id: &str) -> Result<Uuid, AppError> {
    Uuid::parse_str(id).map_err(|e| AppError::Internal(format!("invalid uuid {id}: {e}")))
}

/// The id of a trip that starts with this clip.
fn own_trip_id(clip_id: &str) -> Option<String> {
    Some(derive_trip_id(Uuid::parse_str(clip_id).ok()?).to_string())
}

fn finished_timelapses(conn: &Connection, trip_id: &str) -> Result<i64, AppError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM timelapse_jobs WHERE trip_id = ?1 AND status = ?2",
        params![trip_id, STATUS_DONE],
        |r| r.get(0),
    )?)
}

/// Record that a trip which only gained earlier clips is still the old trip.
/// This uses the same table as merges by hand, so it lasts, and merges that
/// involve the trip keep working. `trips` is what the scan found, before any
/// merges are applied.
pub(super) fn keep_ids(
    conn: &Connection,
    before: &Before,
    trips: &[Trip],
    now_ms: i64,
) -> Result<(), AppError> {
    let clips: HashSet<String> =
        trips.iter().flat_map(|t| t.segments.iter().map(|s| s.id.to_string())).collect();
    hand_on_ids(conn, &before.clips, |id| clips.contains(id), now_ms)?;
    let merges = crate::db::manual_trip_merges::list_merges(conn)?;
    let found: HashSet<String> = trips.iter().map(|t| t.id.to_string()).collect();
    for trip in trips {
        let id = trip.id.to_string();
        let known = merges.contains_key(&id)
            || conn
                .query_row("SELECT 1 FROM trips WHERE id = ?1", [&id], |_| Ok(()))
                .optional()?
                .is_some();
        if known {
            continue;
        }
        // If several trips became one, prefer the one with the most timelapses.
        let mut best: Option<(i64, String)> = None;
        for clip in &trip.segments {
            // The id this clip gives a trip that starts with it, and the trip
            // it was in: the same one, or the one it was merged into by hand.
            let own = derive_trip_id(clip.id).to_string();
            let Some(old) = before.trip_of.get(&clip.id.to_string()) else { continue };
            if (*old != own && merges.get(&own) != Some(old)) || found.contains(&own) {
                continue;
            }
            let done = finished_timelapses(conn, old)?;
            if best.as_ref().is_none_or(|(most, _)| done > *most) {
                best = Some((done, old.clone()));
            }
        }
        if let Some((_, old)) = best {
            crate::db::manual_trip_merges::insert_merge(conn, parse(&old)?, trip.id, now_ms)?;
        }
    }
    Ok(())
}

/// Hand over everything of trips that are now part of another. `trips` is the
/// saved result of the scan. Returns, for each trip whose timelapses came from
/// another trip, which one that was, and the routes to add to each trip.
pub(super) fn absorb_joined_trips(
    conn: &Connection,
    before: &Before,
    trips: &[Trip],
) -> Result<Absorbed, AppError> {
    let mut out = Absorbed::default();
    let trip_now: HashMap<String, String> = trips
        .iter()
        .flat_map(|t| t.segments.iter().map(|s| (s.id.to_string(), t.id.to_string())))
        .collect();
    let current: HashSet<String> = trips.iter().map(|t| t.id.to_string()).collect();
    for trip in trips {
        let id = trip.id.to_string();
        let mut joined: Vec<String> = Vec::new();
        for old in before.trips_starting_in(trip) {
            // All of its clips have to be here, and none of them gone.
            let whole = before.clips[&old].iter().all(|c| trip_now.get(&c.id) == Some(&id));
            if !current.contains(&old) && whole && timelapses_match(conn, before, &old)? {
                joined.push(old);
            }
        }
        if joined.is_empty() {
            continue;
        }

        // Only one trip's timelapses can stay, as there is one per camera and
        // speed. The clips of the others are all still here to make new ones.
        let own = finished_timelapses(conn, &id)?;
        let mut keep = (own, id.clone());
        for old in joined.iter().filter(|_| own == 0) {
            let done = finished_timelapses(conn, old)?;
            if done > keep.0 {
                keep = (done, old.clone());
            }
        }
        for source in joined.iter().chain([&id]).filter(|source| **source != keep.1) {
            conn.execute("DELETE FROM timelapse_jobs WHERE trip_id = ?1", [source])?;
        }
        if keep.1 != id {
            out.timelapses_from.insert(id.clone(), keep.1);
        }

        for old in &joined {
            if let Some(points) = crate::db::trip_gps::load(conn, old)? {
                out.routes.entry(id.clone()).or_default().push((old.clone(), points));
            }
            conn.execute("DELETE FROM trip_gps WHERE trip_id = ?1", [old])?;
            conn.execute(
                "UPDATE manual_trip_merges SET primary_trip_id = ?1 WHERE primary_trip_id = ?2",
                [&id, old],
            )?;
        }
        crate::trips::merge::rewrite_trip_id_columns(conn, &id, &joined)?;
        // The user may have given several of the trips the same tag.
        conn.execute(
            "DELETE FROM tags
             WHERE trip_id = ?1 AND segment_id IS NULL AND source = 'user'
               AND id NOT IN (SELECT MIN(id) FROM tags
                              WHERE trip_id = ?1 AND segment_id IS NULL AND source = 'user'
                              GROUP BY name, category, note, start_ms, end_ms)",
            [&id],
        )?;
        crate::trips::merge::delete_absorbed_trip_rows(conn, &joined)?;
    }
    Ok(out)
}

#[derive(Default)]
pub(super) struct Absorbed {
    timelapses_from: HashMap<String, String>,
    routes: HashMap<String, Vec<(String, Vec<GpsPoint>)>>,
}

/// Whether every finished timelapse shows only clips we know of. If not, some
/// originals disappeared without a trace, and it may be their last copy.
fn timelapses_match(conn: &Connection, before: &Before, trip_id: &str) -> Result<bool, AppError> {
    let length: f64 = before.clips[trip_id].iter().map(|c| c.duration_s).sum();
    let mut stmt = conn.prepare(
        "SELECT speed_curve_json FROM timelapse_jobs WHERE trip_id = ?1 AND status = ?2",
    )?;
    let curves = stmt.query_map([trip_id, STATUS_DONE], |r| r.get::<_, Option<String>>(0))?;
    for curve in curves {
        let curve = curve?.and_then(|json| deserialize_curve(&json));
        if !curve.is_some_and(|c| c.last().is_some_and(|l| l.concat_end <= length + TOLERANCE_S)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Where each stretch of a trip's old timeline is now.
struct Moves(Vec<Move>);

struct Move {
    from: f64,
    to: f64,
    /// `None` if the clip is no longer in the trip.
    by: Option<f64>,
    /// Only for a clip that is now part of another one: that one's length
    /// compared to its own. Two cameras' files of one recording differ by a
    /// fraction of a second.
    joined: Option<f64>,
}

impl Moves {
    /// `None` if none of the clips are in the trip any more.
    fn between(
        old: &[Clip],
        new: &[Clip],
        joined: &HashMap<String, String>,
    ) -> Option<Self> {
        let mut start = 0.0;
        let mut now: HashMap<&str, (f64, f64)> = HashMap::new();
        for clip in new {
            now.insert(&clip.id, (start, clip.duration_s));
            start += clip.duration_s;
        }
        let mut moves: Vec<Move> = Vec::new();
        let mut from = 0.0;
        for clip in old {
            let to = from + clip.duration_s;
            let into = joined.get(&clip.id).and_then(|id| now.get(id.as_str()));
            if let (None, Some((start, length))) = (now.get(clip.id.as_str()), into) {
                let by = Some(start - from);
                // Much shorter means that camera stopped early. Then its
                // timelapse must not claim to show the rest.
                let longer = length - clip.duration_s;
                let scale = if longer > JOINED_SLACK_S || clip.duration_s <= 0.0 {
                    1.0
                } else {
                    length / clip.duration_s
                };
                moves.push(Move { from, to, by, joined: Some(scale) });
                from = to;
                continue;
            }
            let by = now.get(clip.id.as_str()).map(|(now, _)| now - from);
            match moves.last_mut() {
                Some(last) if last.joined.is_none() && same(last.by, by) => last.to = to,
                _ => moves.push(Move { from, to, by, joined: None }),
            }
            from = to;
        }
        // Rounding can put the end of a timelapse just past the last clip.
        moves.last_mut()?.to = f64::INFINITY;
        moves.iter().any(|m| m.by.is_some()).then_some(Self(moves))
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(|m| m.joined.is_none() && same(m.by, Some(0.0)))
    }

    fn all_clips_stayed(&self) -> bool {
        self.0.iter().all(|m| m.by.is_some())
    }

    /// Cuts the curve where clips were added in between. The parts keep their
    /// order, length and speed, so they still match the video file. `None` if
    /// it shows a clip that is no longer in the trip.
    fn curve(&self, curve: &[CurveSegment]) -> Option<Vec<CurveSegment>> {
        let mut out = Vec::new();
        for part in curve {
            for m in &self.0 {
                let (start, end) = (part.concat_start.max(m.from), part.concat_end.min(m.to));
                // A sliver from rounding doesn't count as showing a clip.
                if end <= start || (m.by.is_none() && end - start < TOLERANCE_S) {
                    continue;
                }
                let by = m.by?;
                let place = |at: f64| m.from + by + (at - m.from) * m.joined.unwrap_or(1.0);
                out.push(CurveSegment {
                    concat_start: place(start),
                    concat_end: place(end),
                    rate: part.rate,
                });
            }
        }
        Some(out)
    }

    fn points(&self, points: Vec<GpsPoint>) -> Vec<GpsPoint> {
        points
            .into_iter()
            .filter_map(|p| {
                let m = self.0.iter().find(|m| p.t_offset_s <= m.to)?;
                if m.joined.is_some() {
                    return None; // the clip it joined has points for the same moments
                }
                Some(GpsPoint { t_offset_s: p.t_offset_s + m.by?, ..p })
            })
            .collect()
    }
}

fn same(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() < 1e-6,
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// Move the trips' timelapses and routes to where their footage is now. Must
/// run after the scan's clips are saved and stale rows are gone. Trips without
/// any files aren't in the scan, but a clip can leave them too.
pub(super) fn realign(
    conn: &Connection,
    before: &Before,
    absorbed: Absorbed,
) -> Result<(), AppError> {
    for (id, new) in &load_clips(conn)? {
        let moves_from = |old: &str| Moves::between(before.clips.get(old)?, new, &before.joined);

        let timelapses_from = absorbed.timelapses_from.get(id).unwrap_or(id);
        if let Some(moves) = moves_from(timelapses_from).filter(|m| !m.is_empty()) {
            move_curves(conn, id, &moves)?;
        }

        let routes = absorbed.routes.get(id);
        // A route is only moved as a whole.
        let own = moves_from(id).filter(Moves::all_clips_stayed);
        if routes.is_none() && own.as_ref().is_none_or(Moves::is_empty) {
            continue;
        }
        let saved = crate::db::trip_gps::load(conn, id)?;
        let version: Option<i32> = conn
            .query_row("SELECT parser_version FROM trip_gps WHERE trip_id = ?1", [id], |r| r.get(0))
            .optional()?;
        if saved.is_none() && routes.is_none() {
            continue;
        }
        let mut points = match (saved, own) {
            (Some(saved), Some(own)) => own.points(saved),
            (saved, _) => saved.unwrap_or_default(),
        };
        for (old, route) in routes.into_iter().flatten() {
            if let Some(moves) = moves_from(old).filter(Moves::all_clips_stayed) {
                points.extend(moves.points(route.clone()));
            }
        }
        points.sort_by(|a, b| a.t_offset_s.total_cmp(&b.t_offset_s));
        // Version 0 has it read again from the clips, for the added ones.
        crate::db::trip_gps::upsert(conn, id, &points, version.unwrap_or(0))?;
    }
    Ok(())
}

fn move_curves(conn: &Connection, trip_id: &str, moves: &Moves) -> Result<(), AppError> {
    let mut stmt = conn.prepare(
        "SELECT tier, channel, speed_curve_json FROM timelapse_jobs
         WHERE trip_id = ?1 AND speed_curve_json IS NOT NULL",
    )?;
    let jobs: Vec<(String, String, String)> = stmt
        .query_map([trip_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (tier, channel, json) in jobs {
        let Some(curve) = deserialize_curve(&json) else { continue };
        let Some(curve) = moves.curve(&curve) else { continue };
        conn.execute(
            "UPDATE timelapse_jobs SET speed_curve_json = ?4
             WHERE trip_id = ?1 AND tier = ?2 AND channel = ?3",
            params![trip_id, tier, channel, serialize_curve(&curve)],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::segments::persist_and_gc;
    use crate::model::{derive_segment_id, Channel, Segment};
    use crate::scan::naming::CameraKind;
    use std::path::Path;

    /// Clips by start time and length, as a scan would group them.
    fn trip(root: &Path, clips: &[(i64, f64)]) -> Trip {
        let base = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(12, 0, 0).unwrap();
        let segments: Vec<Segment> = clips
            .iter()
            .map(|&(at, duration_s)| {
                let path = root.join(format!("{at}.MP4"));
                std::fs::write(&path, b"clip").unwrap();
                let start_time = base + chrono::Duration::seconds(at);
                Segment {
                    id: derive_segment_id(&format!("{at}.MP4"), start_time),
                    start_time,
                    duration_s,
                    is_event: false,
                    channels: vec![Channel {
                        label: "Front".into(),
                        file_path: path.to_string_lossy().into_owned(),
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
            })
            .collect();
        Trip {
            id: crate::model::derive_trip_id(segments[0].id),
            start_time: segments[0].start_time,
            end_time: segments.last().unwrap().start_time,
            segments,
            camera_kind: CameraKind::WolfBox,
            gps_supported: true,
            archive_only: false,
        }
    }

    fn tag(conn: &Connection, trip: &str, name: &str) {
        conn.execute(
            "INSERT INTO tags (trip_id, name, category, source, created_ms) VALUES (?1, ?2, 'c', 'user', 0)",
            params![trip, name],
        )
        .unwrap();
    }

    fn tags(conn: &Connection, trip: &str) -> Vec<String> {
        let mut stmt = conn.prepare("SELECT name FROM tags WHERE trip_id = ?1 ORDER BY name").unwrap();
        let rows = stmt.query_map([trip], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn tags_survive_importing_earlier_clips_of_the_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory_with_root(dir.path()).unwrap();
        let mut conn = db.lock().unwrap();
        let events = trip(dir.path(), &[(180, 60.0), (240, 60.0)]);
        persist_and_gc(&mut conn, std::slice::from_ref(&events), 1000, dir.path()).unwrap();
        tag(&conn, &events.id.to_string(), "crash");

        let whole = trip(dir.path(), &[(0, 180.0), (180, 60.0), (240, 60.0)]);
        let shown = persist_and_gc(&mut conn, &[whole], 2000, dir.path()).unwrap();
        assert_eq!(tags(&conn, &shown[0].id.to_string()), ["crash"]);
    }

    /// Start, end and speed of each part.
    type Curve = Vec<(f64, f64, u32)>;

    struct Library {
        dir: tempfile::TempDir,
        db: crate::db::DbHandle,
        scans: std::cell::Cell<i64>,
    }

    impl Library {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = crate::db::open_in_memory_with_root(dir.path()).unwrap();
            Self { dir, db, scans: 1.into() }
        }

        /// Saves a scan that found these trips. Returns their ids.
        fn scan(&self, trips: &[&[(i64, f64)]]) -> Vec<String> {
            self.scans.set(self.scans.get() + 1);
            let trips: Vec<Trip> = trips.iter().map(|t| trip(self.dir.path(), t)).collect();
            let mut conn = self.db.lock().unwrap();
            persist_and_gc(&mut conn, &trips, self.scans.get() * 1000, self.dir.path())
                .unwrap()
                .iter()
                .map(|t| t.id.to_string())
                .collect()
        }

        fn timelapse(&self, trip: &str, channel: &str, curve: &[(f64, f64, u32)]) {
            let curve: Vec<CurveSegment> = curve
                .iter()
                .map(|&(concat_start, concat_end, rate)| CurveSegment { concat_start, concat_end, rate })
                .collect();
            self.db.lock().unwrap().execute(
                "INSERT INTO timelapse_jobs
                     (trip_id, tier, channel, status, output_path, created_at_ms, speed_curve_json)
                 VALUES (?1, '16x', ?2, 'done', ?3, 0, ?4)",
                params![trip, channel, format!("Timelapses/{trip}_16x_{channel}.mp4"), serialize_curve(&curve)],
            )
            .unwrap();
        }

        /// Trip, file and curve of every timelapse.
        fn timelapses(&self) -> Vec<(String, String, Curve)> {
            let conn = self.db.lock().unwrap();
            let mut stmt = conn
                .prepare("SELECT trip_id, output_path, speed_curve_json FROM timelapse_jobs ORDER BY output_path")
                .unwrap();
            let rows = stmt.query_map([], |r| {
                let curve = deserialize_curve(&r.get::<_, String>(2)?).unwrap();
                Ok((r.get(0)?, r.get(1)?, curve.iter().map(|c| (c.concat_start, c.concat_end, c.rate)).collect()))
            });
            rows.unwrap().map(Result::unwrap).collect()
        }

        fn route(&self, trip: &str, at: &[f64]) {
            let points: Vec<GpsPoint> = at
                .iter()
                .map(|t| serde_json::from_value(serde_json::json!({
                    "tOffsetS": t, "lat": t, "lon": 0.0, "speedMps": 0.0,
                    "headingDeg": 0.0, "altitudeM": 0.0, "fixOk": true,
                })).unwrap())
                .collect();
            crate::db::trip_gps::upsert(&self.db.lock().unwrap(), trip, &points, 9).unwrap();
        }

        /// Where each point is now, and where it was (kept as its latitude).
        fn routes(&self, trip: &str) -> Vec<(f64, f64)> {
            let points = crate::db::trip_gps::load(&self.db.lock().unwrap(), trip).unwrap();
            points.unwrap_or_default().iter().map(|p| (p.t_offset_s, p.lat)).collect()
        }

        fn tag(&self, trip: &str, name: &str) {
            tag(&self.db.lock().unwrap(), trip, name);
        }

        fn tags(&self, trip: &str) -> Vec<String> {
            tags(&self.db.lock().unwrap(), trip)
        }

        fn count(&self, sql: &str) -> i64 {
            self.db.lock().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
        }
    }

    const A: (i64, f64) = (0, 180.0);
    const B: (i64, f64) = (180, 60.0);
    const C: (i64, f64) = (240, 60.0);
    const D: (i64, f64) = (300, 180.0);
    const E: (i64, f64) = (480, 60.0);

    #[test]
    fn a_trip_that_gains_earlier_clips_keeps_everything() {
        let lib = Library::new();
        let old = lib.scan(&[&[B, C]]).remove(0);
        lib.timelapse(&old, "F", &[(0.0, 50.0, 16), (50.0, 70.0, 1), (70.0, 120.0, 16)]);
        lib.route(&old, &[0.0, 100.0]);
        for _ in 0..2 {
            // Scanning again must not move anything twice.
            assert_eq!(lib.scan(&[&[A, B, C]]), [old.as_str()]);
            let file = format!("Timelapses/{old}_16x_F.mp4");
            let curve = vec![(180.0, 230.0, 16), (230.0, 250.0, 1), (250.0, 300.0, 16)];
            assert_eq!(lib.timelapses(), [(old.clone(), file, curve)]);
            assert_eq!(lib.routes(&old), [(180.0, 0.0), (280.0, 100.0)]);
            assert_eq!(lib.count("SELECT COUNT(*) FROM trips"), 1);
            // Read again from the clips, to add the new part.
            assert_eq!(lib.count("SELECT parser_version FROM trip_gps"), 0);
        }
    }

    #[test]
    fn a_clip_added_in_between_leaves_a_gap_in_the_timelapse() {
        let lib = Library::new();
        let id = lib.scan(&[&[A, C]]).remove(0);
        lib.timelapse(&id, "F", &[(0.0, 240.0, 8)]);
        assert_eq!(lib.scan(&[&[A, B, C]]), [id.as_str()]);
        assert_eq!(lib.timelapses()[0].2, [(0.0, 180.0, 8), (240.0, 300.0, 8)]);
        // A clip at the end changes nothing.
        lib.scan(&[&[A, B, C, D]]);
        assert_eq!(lib.timelapses()[0].2, [(0.0, 180.0, 8), (240.0, 300.0, 8)]);
    }

    #[test]
    fn a_clip_that_leaves_closes_the_gap_in_the_timelapse() {
        let lib = Library::new();
        let id = lib.scan(&[&[A, C]]).remove(0);
        lib.timelapse(&id, "F", &[(0.0, 240.0, 8)]);
        lib.scan(&[&[A, B, C]]);
        lib.scan(&[&[A, C]]);
        let whole = [(0.0, 180.0, 8), (180.0, 240.0, 8)];
        assert_eq!(lib.timelapses()[0].2, whole);
        // It shows this one, so its place can't be worked out.
        lib.scan(&[&[C]]);
        assert_eq!(lib.timelapses()[0].2, whole);
    }

    #[test]
    fn trips_that_become_one_combine_their_tags_and_routes() {
        let lib = Library::new();
        let ids = lib.scan(&[&[B], &[E]]);
        for id in &ids {
            lib.tag(id, "commute");
        }
        lib.tag(&ids[1], "crash");
        lib.timelapse(&ids[1], "F", &[(0.0, 60.0, 8)]);
        lib.route(&ids[0], &[10.0]);
        lib.route(&ids[1], &[20.0]);

        // The one with a timelapse gives the trip its id.
        assert_eq!(lib.scan(&[&[A, B, C, D, E]]), [ids[1].as_str()]);
        assert_eq!(lib.tags(&ids[1]), ["commute", "crash"]);
        assert_eq!(lib.timelapses()[0].2, [(480.0, 540.0, 8)]);
        assert_eq!(lib.routes(&ids[1]), [(190.0, 10.0), (500.0, 20.0)]);
        assert_eq!(lib.count("SELECT COUNT(*) FROM trips"), 1);
        assert_eq!(lib.count("SELECT COUNT(*) FROM trip_gps"), 1);
    }

    #[test]
    fn a_later_trips_timelapses_move_to_the_trip_it_joins() {
        let lib = Library::new();
        let ids = lib.scan(&[&[A], &[D]]);
        lib.timelapse(&ids[1], "F", &[(0.0, 180.0, 8)]);
        // The first trip's first clip is still first, so its id stays.
        assert_eq!(lib.scan(&[&[A, B, C, D]]), [ids[0].as_str()]);
        let moved = lib.timelapses();
        assert_eq!(moved[0].0, ids[0]);
        assert_eq!(moved[0].2, [(300.0, 480.0, 8)]);

        // The file keeps its name, and cleaning up must not take it.
        let folder = lib.dir.path().join("Timelapses");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(lib.dir.path().join(&moved[0].1), b"video").unwrap();
        assert_eq!(crate::timelapse::cleanup::count_orphan_timelapse_files(&lib.db).unwrap(), 0);
        std::fs::write(folder.join(format!("{}_8x_F.mp4", ids[1])), b"video").unwrap();
        assert_eq!(crate::timelapse::cleanup::count_orphan_timelapse_files(&lib.db).unwrap(), 1);
    }

    #[test]
    fn a_timelapse_that_may_be_the_last_copy_stays_where_it_is() {
        // A clip that was deleted, and one that vanished without a trace.
        for deleted in [true, false] {
            let lib = Library::new();
            let ids = lib.scan(&[&[A], &[C, D]]);
            lib.timelapse(&ids[1], "F", &[(0.0, 240.0, 8)]);
            lib.tag(&ids[1], "crash");
            let sql = if deleted {
                "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE duration_s = 180 AND start_time_ms > (SELECT MIN(start_time_ms) FROM segments)"
            } else {
                "DELETE FROM segments WHERE duration_s = 180 AND start_time_ms > (SELECT MIN(start_time_ms) FROM segments)"
            };
            assert_eq!(lib.db.lock().unwrap().execute(sql, []).unwrap(), 1);
            assert_eq!(lib.scan(&[&[A, B, C]]), [ids[0].as_str()]);
            assert_eq!(lib.timelapses()[0].0, ids[1]);
            assert_eq!(lib.timelapses()[0].2, [(0.0, 240.0, 8)]);
            assert_eq!(lib.tags(&ids[1]), ["crash"]);
        }
    }

    #[test]
    fn merges_by_hand_survive_earlier_clips() {
        let far: (i64, f64) = (9000, 60.0);
        for primary in [0, 1] {
            let lib = Library::new();
            let ids = lib.scan(&[&[B, C], &[far]]);
            let id = |i: usize| Uuid::parse_str(&ids[i]).unwrap();
            crate::db::manual_trip_merges::insert_merge(
                &lib.db.lock().unwrap(), id(primary), id(1 - primary), 0,
            )
            .unwrap();
            assert_eq!(lib.scan(&[&[B, C], &[far]]), [ids[primary].as_str()]);
            lib.tag(&ids[primary], "crash");
            for _ in 0..2 {
                let now = lib.scan(&[&[A, B, C], &[far]]);
                assert_eq!(now, [ids[primary].as_str()], "primary {primary}");
                assert_eq!(lib.tags(&now[0]), ["crash"]);
            }
        }
    }

    #[test]
    fn a_trip_without_its_first_clip_is_still_the_same_trip() {
        // Deleted in the app, which keeps a row if there is a timelapse.
        for timelapse in [true, false] {
            let lib = Library::new();
            let old = lib.scan(&[&[A, B, C, D]]).remove(0);
            if timelapse {
                lib.timelapse(&old, "F", &[(0.0, 480.0, 8)]);
            }
            for (gone, left) in [(A, &[B, C, D][..]), (B, &[C, D])] {
                let id = trip(lib.dir.path(), &[gone]).segments[0].id.to_string();
                {
                    let conn = lib.db.lock().unwrap();
                    before_removing(&conn, std::slice::from_ref(&id));
                    let sql = if timelapse {
                        "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = ?1"
                    } else {
                        "DELETE FROM segments WHERE id = ?1"
                    };
                    assert_eq!(conn.execute(sql, [&id]).unwrap(), 1);
                }
                assert_eq!(lib.scan(&[left]), [old.as_str()]);
            }
            assert_eq!(lib.count("SELECT COUNT(*) FROM trips"), 1);
            if timelapse {
                assert_eq!(lib.timelapses()[0].2, [(0.0, 480.0, 8)]);
            }
            // And when the clips come back.
            assert_eq!(lib.scan(&[&[A, B, C, D]]), [old.as_str()]);
        }
    }

    #[test]
    fn a_trip_merged_by_hand_stays_together_without_its_first_clips() {
        let (x, y): ((i64, f64), (i64, f64)) = ((9000, 60.0), (9060, 60.0));
        let lib = Library::new();
        let ids = lib.scan(&[&[A, B], &[x, y]]);
        let id = |i: usize| Uuid::parse_str(&ids[i]).unwrap();
        crate::db::manual_trip_merges::insert_merge(&lib.db.lock().unwrap(), id(0), id(1), 0).unwrap();
        lib.scan(&[&[A, B], &[x, y]]);
        // Removed outside the app, so only the scan notices.
        assert_eq!(lib.scan(&[&[B], &[y]]), [ids[0].as_str()]);
    }

    #[test]
    fn a_trip_that_splits_is_not_joined_again() {
        let lib = Library::new();
        let old = lib.scan(&[&[A, B, C, D]]).remove(0);
        let now = lib.scan(&[&[A, B], &[D]]);
        assert_eq!(now.len(), 2);
        assert_eq!(now[0], old);
    }

    /// A VIOFO's cameras used to be two clips if their names were more than 3
    /// seconds apart. Scans now find one clip with both.
    #[test]
    fn a_clip_that_joins_another_one_keeps_its_tags_and_timelapses() {
        let lib = Library::new();
        // Front and rear of two recordings, each a clip of its own.
        let (f1, r1, f2, r2) = ((0, 180.0), (4, 180.2), (180, 60.0), (185, 60.0));
        let id = lib.scan(&[&[f1, r1, f2, r2]]).remove(0);
        lib.timelapse(&id, "front", &[(0.0, 180.0, 16), (360.2, 420.2, 16)]);
        lib.timelapse(&id, "rear", &[(180.0, 360.2, 16), (420.2, 480.2, 16)]);
        lib.route(&id, &[10.0, 190.0, 370.2]);
        let mut joined = trip(lib.dir.path(), &[f1, f2]);
        for (clip, rear) in joined.segments.iter_mut().zip([r1, r2]) {
            clip.channels.extend(trip(lib.dir.path(), &[rear]).segments.remove(0).channels);
        }
        let front = joined.segments[0].id.to_string();
        let rear = trip(lib.dir.path(), &[r1]).segments[0].id.to_string();
        let mut conn = lib.db.lock().unwrap();
        for (clip, name) in [(&front, "both"), (&rear, "both"), (&rear, "crash")] {
            crate::db::tags::insert_user_tag_for_segments(&mut conn, std::slice::from_ref(clip), name, None).unwrap();
        }
        // What a scan said about the rear camera's clip isn't true for both.
        conn.execute(
            "INSERT INTO tags (segment_id, name, category, source, scan_id, created_ms)
             VALUES (?1, 'silent', 'c', 'system', 's', 0)",
            [&rear],
        )
        .unwrap();

        let shown = persist_and_gc(&mut conn, &[joined], 9000, lib.dir.path()).unwrap();
        assert_eq!(shown[0].id.to_string(), id);
        let mut names: Vec<String> = crate::db::tags::tags_for_segment(&conn, &front)
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        names.sort();
        assert_eq!(names, ["both", "crash"]);
        // Otherwise they could never be made again.
        assert!(!crate::timelapse::coverage::may_hold_only_copy(&conn, &id).unwrap());
        drop(conn);

        assert_eq!(lib.count("SELECT count(*) FROM segments"), 2);
        assert_eq!(lib.count("SELECT count(*) FROM tags"), 2);
        for (_, file, curve) in lib.timelapses() {
            let curve: Vec<_> = curve.iter().map(|c| (c.0.round(), c.1.round(), c.2)).collect();
            assert_eq!(curve, [(0.0, 180.0, 16), (180.0, 240.0, 16)], "{file}");
        }
        // The rear clip's points are for the same moments as the front's.
        let at: Vec<f64> = lib.routes(&id).iter().map(|p| p.0.round()).collect();
        assert_eq!(at, [10.0, 190.0]);
    }

    fn only_copy(lib: &Library, trip: &str) -> bool {
        crate::timelapse::coverage::may_hold_only_copy(&lib.db.lock().unwrap(), trip).unwrap()
    }

    #[test]
    fn other_clips_cannot_stand_in_for_deleted_ones() {
        // The user deletes a trip's only original, and keeps its timelapse.
        // Then a longer clip of the same drive turns up.
        for forgotten in [false, true] {
            let lib = Library::new();
            let id = lib.scan(&[&[B]]).remove(0);
            lib.timelapse(&id, "F", &[(0.0, 60.0, 16)]);
            let clip = trip(lib.dir.path(), &[B]).segments.remove(0);
            std::fs::remove_file(&clip.channels[0].file_path).unwrap();
            let clip = clip.id.to_string();
            let trash = |_: &Path| Ok(());
            crate::tags::commands::delete_segments(&lib.db, &[clip], &HashMap::new(), true, true, &trash).unwrap();
            if forgotten {
                // Versions up to 0.10.2 kept no row.
                lib.db.lock().unwrap().execute("DELETE FROM segments", []).unwrap();
            }
            lib.scan(&[]);
            lib.scan(&[&[D]]);
            // They become one trip, such as by a merge or a clip in between.
            let conn = lib.db.lock().unwrap();
            conn.execute("UPDATE segments SET trip_id = ?1", [&id]).unwrap();
            drop(conn);
            assert!(only_copy(&lib, &id), "forgotten: {forgotten}");
        }
    }

    #[test]
    fn a_clip_deleted_outside_the_app_keeps_its_place_in_the_timelapse() {
        let lib = Library::new();
        let id = lib.scan(&[&[A, B, C]]).remove(0);
        lib.timelapse(&id, "F", &[(0.0, 300.0, 16)]);
        std::fs::remove_file(lib.dir.path().join("180.MP4")).unwrap();
        lib.scan(&[&[A, C]]);
        assert_eq!(lib.count("SELECT count(*) FROM segments WHERE is_tombstone = 1"), 1);
        assert_eq!(lib.timelapses()[0].2, [(0.0, 300.0, 16)]);
        assert!(only_copy(&lib, &id));
        // It is found again.
        lib.scan(&[&[A, B, C]]);
        assert_eq!(lib.count("SELECT count(*) FROM segments WHERE is_tombstone = 1"), 0);
        assert!(!only_copy(&lib, &id));
    }

    #[test]
    fn originals_of_a_forgotten_trip_replace_its_tombstone() {
        let lib = Library::new();
        let id = lib.scan(&[&[A, B, C]]).remove(0);
        lib.timelapse(&id, "F", &[(0.0, 300.0, 16)]);
        for at in [0, 180, 240] {
            std::fs::remove_file(lib.dir.path().join(format!("{at}.MP4"))).unwrap();
        }
        lib.db.lock().unwrap().execute("DELETE FROM segments", []).unwrap();
        lib.scan(&[]);
        let rows = "SELECT count(*) FROM segments";
        let gone = "SELECT CAST(TOTAL(duration_s) AS INTEGER) FROM segments WHERE is_tombstone = 1";
        assert_eq!((lib.count(rows), lib.count(gone)), (1, 300));
        // The last clip comes back, then all of them.
        lib.scan(&[&[A, C]]);
        assert_eq!((lib.count(rows), lib.count(gone)), (3, 60));
        assert!(only_copy(&lib, &id));
        assert_eq!(lib.scan(&[&[A, B, C]]), [id.as_str()]);
        assert_eq!((lib.count(rows), lib.count(gone)), (3, 0));
        assert!(!only_copy(&lib, &id));
        assert_eq!(lib.timelapses()[0].2, [(0.0, 300.0, 16)]);
    }

    #[test]
    fn a_later_clip_does_not_replace_the_tombstone_of_a_forgotten_trip() {
        // The first clip was deleted before the others, so the trip's saved
        // start is the second clip's.
        let lib = Library::new();
        let id = lib.scan(&[&[C]]).remove(0);
        lib.timelapse(&id, "F", &[(0.0, 60.0, 16)]);
        lib.scan(&[&[C, D]]);
        std::fs::remove_file(lib.dir.path().join("240.MP4")).unwrap();
        assert_eq!(lib.scan(&[&[D]]), [id.as_str()]);
        std::fs::remove_file(lib.dir.path().join("300.MP4")).unwrap();
        lib.db.lock().unwrap().execute("DELETE FROM segments", []).unwrap();
        lib.scan(&[]);
        assert_eq!(lib.scan(&[&[D]]), [id.as_str()]);
        assert!(only_copy(&lib, &id));
    }

    #[test]
    fn a_merge_survives_a_first_clip_that_an_older_version_deleted() {
        let lib = Library::new();
        let far = (9000, 60.0);
        let ids = lib.scan(&[&[A, B], &[far]]);
        {
            let conn = lib.db.lock().unwrap();
            let now = chrono::Utc::now().timestamp_millis();
            crate::db::manual_trip_merges::insert_merge(&conn, parse(&ids[0]).unwrap(), parse(&ids[1]).unwrap(), now)
                .unwrap();
        }
        assert_eq!(lib.scan(&[&[A, B], &[far]]), [ids[0].as_str()]);
        lib.timelapse(&ids[0], "F", &[(0.0, 300.0, 16)]);
        // It kept a tombstone, but didn't hand on the trip's id.
        std::fs::remove_file(lib.dir.path().join("0.MP4")).unwrap();
        lib.db
            .lock()
            .unwrap()
            .execute("UPDATE segments SET is_tombstone = 1, master_path = '' WHERE duration_s = 180", [])
            .unwrap();
        assert_eq!(lib.scan(&[&[B], &[far]]), [ids[0].as_str()]);
    }
}
