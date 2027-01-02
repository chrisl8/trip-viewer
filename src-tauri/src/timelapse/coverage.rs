//! Decides whether a trip's timelapses are complete enough that its
//! originals can be deleted without losing a camera or speed for good.
//!
//! This is the single definition behind the "reclaimable" list, the
//! delete dialogs, and the delete command itself. Having *a* finished
//! timelapse is not enough: a trip with only its interior 8x render done
//! would lose all front and rear footage. Nor is a finished timelapse
//! enough if it lacks some of the footage, because clips joined the trip
//! after it was made or the encoder never picked them up.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::db::timelapse_jobs::STATUS_DONE;
use crate::error::AppError;
use crate::scan::grouping::{
    camera_folders, find_sibling_in_listing, fuzzy_window_s, read_camera_listing, ListingEntry,
};
use crate::scan::naming;
use crate::timelapse::speed_curve::deserialize_curve;
use crate::timelapse::types::{Channel, Tier};
use crate::timelapse::worker::is_covering_sibling;

const TIERS: [Tier; 3] = [Tier::Tier8x, Tier::Tier16x, Tier::Tier60x];

/// Slack when comparing summed durations. Only absorbs rounding; an
/// encode's curve otherwise matches its footage exactly.
const DURATION_TOLERANCE_S: f64 = 0.1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingTimelapse {
    pub tier: Tier,
    pub channel: Channel,
    /// The timelapse exists but lacks some of the trip's footage.
    pub outdated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TripCoverage {
    pub trip_id: String,
    /// Timelapses the trip should have: every tier for every camera that
    /// recorded.
    pub expected: usize,
    /// Expected timelapses that aren't finished, whose file is gone, or
    /// that lack some of the footage.
    pub missing: Vec<MissingTimelapse>,
    /// Cameras that recorded but that no timelapse can show, such as "Channel
    /// A". Their originals are always the only copy.
    pub unsupported: Vec<String>,
}

impl TripCoverage {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty() && self.unsupported.is_empty()
    }
}

/// Slack for `may_hold_only_copy`. Losing less than this isn't worth refusing
/// a merge or a rebuild for.
const ONLY_COPY_TOLERANCE_S: f64 = 1.0;

/// Whether the trip's finished timelapses may show footage whose originals
/// are gone, so that replacing or dropping them would lose it for good. True
/// if all or some originals were deleted, or if a timelapse is longer than
/// the clips that are left. That happens when one clip of a trip is imported
/// again after all of them were deleted.
pub fn may_hold_only_copy(conn: &Connection, trip_id: &str) -> Result<bool, AppError> {
    let (live, deleted, live_s): (i64, i64, f64) = conn.query_row(
        "SELECT COUNT(*) FILTER (WHERE is_tombstone = 0),
                COUNT(*) FILTER (WHERE is_tombstone = 1),
                TOTAL(duration_s) FILTER (WHERE is_tombstone = 0)
         FROM segments WHERE trip_id = ?1",
        [trip_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if live == 0 || deleted > 0 {
        return Ok(true);
    }
    let mut stmt = conn.prepare(
        "SELECT speed_curve_json FROM timelapse_jobs
         WHERE trip_id = ?1 AND status = ?2 AND speed_curve_json IS NOT NULL",
    )?;
    let curves = stmt.query_map([trip_id, STATUS_DONE], |r| r.get::<_, String>(0))?;
    for curve in curves {
        let end_s = deserialize_curve(&curve?).and_then(|c| c.last().map(|l| l.concat_end));
        if end_s.is_some_and(|end| end > live_s + ONLY_COPY_TOLERANCE_S) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Directory listings, sorted by start time and shared across lookups, so
/// assessing many trips reads each folder once. `None` = the folder couldn't be read.
type Listings = HashMap<PathBuf, Option<Vec<ListingEntry>>>;

pub fn assess_trips(
    conn: &Connection,
    archive_root: &Path,
    trip_ids: &[String],
) -> Result<Vec<TripCoverage>, AppError> {
    let mut listings = Listings::new();
    trip_ids
        .iter()
        .map(|id| assess_trip(conn, archive_root, id, &mut listings))
        .collect()
}

/// How much of the trip's timeline a finished timelapse shows.
struct Encoded {
    footage_s: f64,
    /// The stretches of the timeline it shows, in order.
    spans: Vec<(f64, f64)>,
}

fn assess_trip(
    conn: &Connection,
    archive_root: &Path,
    trip_id: &str,
    listings: &mut Listings,
) -> Result<TripCoverage, AppError> {
    let mut done: HashMap<(String, String), Encoded> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT tier, channel, output_path, speed_curve_json FROM timelapse_jobs
         WHERE trip_id = ?1 AND status = ?2 AND output_path IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![trip_id, STATUS_DONE], |r| {
        Ok((
            (r.get(0)?, r.get(1)?),
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (key, rel, curve) = row?;
        if crate::paths::from_archive_relative(&rel, archive_root).exists() {
            // No readable curve means we can't tell what it shows, so it
            // counts as showing nothing.
            let curve = curve.and_then(|c| deserialize_curve(&c)).unwrap_or_default();
            done.insert(
                key,
                Encoded {
                    footage_s: curve.iter().map(|c| c.concat_end - c.concat_start).sum(),
                    spans: curve.iter().map(|c| (c.concat_start, c.concat_end)).collect(),
                },
            );
        }
    }

    let mut stmt = conn.prepare(
        "SELECT master_path, duration_s, is_tombstone FROM segments WHERE trip_id = ?1",
    )?;
    let mut originals = Vec::new();
    let mut deleted_s = 0.0;
    let rows = stmt.query_map([trip_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, bool>(2)?))
    })?;
    for row in rows {
        let (rel, duration_s, is_tombstone) = row?;
        if is_tombstone {
            deleted_s += duration_s;
        } else {
            let master = crate::paths::from_archive_relative(&rel, archive_root);
            originals.push(Clip { master, duration_s });
        }
    }
    let timeline_s = deleted_s + originals.iter().map(|c| c.duration_s).sum::<f64>();

    let mut expected = 0;
    let mut missing = Vec::new();
    for (channel, clips) in recorded_clips(&originals, listings)? {
        for tier in TIERS {
            expected += 1;
            let key = (tier.as_str().to_string(), channel.as_str().to_string());
            let outdated = match done.get(&key) {
                None => false,
                Some(encoded) => {
                    // Already-deleted originals still count towards the
                    // timelapse's footage and could hide an addition, so
                    // there also check that the timelapses together show
                    // the timeline's whole length. Any one channel may
                    // have gaps because its camera was off.
                    let outgrown = deleted_s > 0.0 && !originals.is_empty() && {
                        let spans = done
                            .iter()
                            .filter(|((t, _), _)| *t == key.0)
                            .flat_map(|(_, e)| e.spans.iter().copied());
                        timeline_s > shown_s(spans.collect()) + DURATION_TOLERANCE_S
                    };
                    if !outgrown && shows_all(encoded, &clips) {
                        continue;
                    }
                    true
                }
            };
            missing.push(MissingTimelapse { tier, channel, outdated });
        }
    }
    Ok(TripCoverage {
        trip_id: trip_id.to_string(),
        expected,
        missing,
        unsupported: unsupported_cameras(&originals, listings)?,
    })
}

/// How much of the timeline these stretches cover together.
fn shown_s(mut spans: Vec<(f64, f64)>) -> f64 {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut total, mut reached) = (0.0, 0.0_f64);
    for (start, end) in spans {
        total += (end - start.max(reached)).max(0.0);
        reached = reached.max(end);
    }
    total
}

struct Clip {
    master: PathBuf,
    duration_s: f64,
}

/// One camera's file for a clip. `None` = no file was recognized.
struct CameraClip {
    file: Option<PathBuf>,
    duration_s: f64,
}

/// Whether a timelapse is long enough to contain all of these clips.
fn shows_all(encoded: &Encoded, clips: &[CameraClip]) -> bool {
    let fits = |needed_s: f64| needed_s <= encoded.footage_s + DURATION_TOLERANCE_S;
    if fits(clips.iter().map(|c| c.duration_s).sum()) {
        return true;
    }
    // The encoder leaves out broken stub files. Telling those apart means
    // opening every file, so only do it when the lengths disagree.
    fits(
        clips
            .iter()
            .filter(|c| {
                c.file
                    .as_deref()
                    .is_none_or(|f| is_covering_sibling(f, c.duration_s))
            })
            .map(|c| c.duration_s)
            .sum(),
    )
}

/// The clips each camera recorded, for cameras with at least one. Errs
/// toward expecting more: if the originals can't be seen at all we can't
/// rule any camera out, and a clip no camera claims (an unrecognized
/// filename) is expected in the front timelapse.
fn recorded_clips(
    originals: &[Clip],
    listings: &mut Listings,
) -> Result<Vec<(Channel, Vec<CameraClip>)>, AppError> {
    let reachable = originals.iter().any(|c| c.master.exists());
    let mut out: Vec<(Channel, Vec<CameraClip>)> =
        Channel::ALL.iter().map(|c| (*c, Vec::new())).collect();
    for clip in originals {
        let nearby = nearby_files(&clip.master, listings);
        let mut claimed = false;
        for (channel, clips) in &mut out {
            let file = find_sibling_in_listing(&clip.master, channel.label(), nearby)?;
            if file.is_some() {
                claimed = true;
                clips.push(CameraClip { file, duration_s: clip.duration_s });
            }
        }
        if !claimed {
            out[0].1.push(CameraClip { file: None, duration_s: clip.duration_s });
        }
    }
    // Only one kind of camera has mirror channels, so don't guess those.
    let mirror = |c: Channel| matches!(c, Channel::LeftMirror | Channel::RightMirror);
    out.retain(|(channel, clips)| !clips.is_empty() || (!reachable && !mirror(*channel)));
    Ok(out)
}

/// Labels of the cameras that recorded but aren't in `Channel::ALL`.
fn unsupported_cameras(
    originals: &[Clip],
    listings: &mut Listings,
) -> Result<Vec<String>, AppError> {
    let mut found = BTreeSet::new();
    for clip in originals {
        let nearby = nearby_files(&clip.master, listings);
        for file in nearby {
            let label = &file.parsed.channel_label;
            if Channel::ALL.iter().any(|c| c.label() == label) || found.contains(label) {
                continue;
            }
            if find_sibling_in_listing(&clip.master, label, nearby)?.is_some() {
                found.insert(label.clone());
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// Files in the clip's camera folders that start close enough to belong to it.
fn nearby_files<'a>(master: &Path, listings: &'a mut Listings) -> &'a [ListingEntry] {
    let (Some(parent), Ok(anchor)) = (master.parent(), naming::parse_path(master)) else {
        return &[];
    };
    let listing = listings.entry(parent.to_path_buf()).or_insert_with(|| {
        let mut listing = read_camera_listing(parent).ok()?;
        listing.sort_by_key(|e| e.parsed.start_time);
        Some(listing)
    });
    let Some(listing) = listing else { return &[] };
    let window = chrono::Duration::seconds(fuzzy_window_s(anchor.camera_kind));
    let from = listing.partition_point(|e| e.parsed.start_time < anchor.start_time - window);
    let to = listing.partition_point(|e| e.parsed.start_time <= anchor.start_time + window);
    &listing[from..to]
}

/// Refuse to delete originals from a trip whose timelapses are
/// incomplete unless the user explicitly accepted losing the footage.
///
/// `files` is what would be deleted per segment, master file first. A file
/// in a folder the timelapses never look in was not checked, so it counts
/// as incomplete.
pub fn ensure_originals_deletable(
    conn: &Connection,
    archive_root: &Path,
    segment_ids: &[String],
    files: &HashMap<String, Vec<String>>,
    accept_incomplete: bool,
) -> Result<(), AppError> {
    if accept_incomplete {
        return Ok(());
    }
    let mut trip_ids = BTreeSet::new();
    for seg_id in segment_ids {
        let row: Option<(String, bool)> = conn
            .query_row(
                "SELECT trip_id, is_tombstone FROM segments WHERE id = ?1",
                [seg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((_, true)) => {} // originals already gone
            Some((trip_id, false)) => {
                trip_ids.insert(trip_id);
            }
            None => {
                return Err(AppError::IncompleteTimelapses(
                    "a selected segment isn't in the library, so its timelapses can't be checked"
                        .into(),
                ))
            }
        }
    }
    let mut folders: HashMap<&Path, Vec<PathBuf>> = HashMap::new();
    for paths in segment_ids.iter().filter_map(|id| files.get(id)) {
        let mut parents = paths.iter().filter_map(|p| Path::new(p).parent());
        let Some(master_dir) = parents.next() else { continue };
        let known = folders
            .entry(master_dir)
            .or_insert_with(|| camera_folders(master_dir));
        if parents.any(|p| !known.iter().any(|k| k == p)) {
            return Err(AppError::IncompleteTimelapses(
                "some cameras' files are in folders that timelapses don't cover".into(),
            ));
        }
    }
    let trip_ids: Vec<String> = trip_ids.into_iter().collect();
    let incomplete: Vec<String> = assess_trips(conn, archive_root, &trip_ids)?
        .iter()
        .filter(|c| !c.is_complete())
        .map(|c| {
            let mut why = Vec::new();
            if !c.missing.is_empty() {
                why.push(format!("{} of {} missing or out of date", c.missing.len(), c.expected));
            }
            if !c.unsupported.is_empty() {
                why.push(format!("none can show: {}", c.unsupported.join(", ")));
            }
            why.join(", ")
        })
        .collect();
    if incomplete.is_empty() {
        Ok(())
    } else {
        Err(AppError::IncompleteTimelapses(incomplete.join("; ")))
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Temp archive root, removed on drop.
    pub struct TestArchive(pub PathBuf);

    impl TestArchive {
        pub fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("tv-coverage-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("Videos")).unwrap();
            std::fs::create_dir_all(dir.join("Timelapses")).unwrap();
            Self(dir)
        }

        /// A one-segment trip (segment id `seg-<trip>`) recorded by the
        /// cameras in `channels`, e.g. "FIR". `hour` keeps trips apart.
        pub fn add_trip(&self, conn: &Connection, trip: &str, hour: u32, channels: &str) {
            for c in channels.chars() {
                std::fs::write(self.0.join(Self::video(hour, c)), b"x").unwrap();
            }
            conn.execute(
                "INSERT INTO trips (id, start_time_ms, end_time_ms, camera_kind, gps_supported, last_seen_ms)
                 VALUES (?1, 0, 60000, 'wolfBox', 1, 1000)",
                [trip],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, is_event,
                                       camera_kind, gps_supported, last_seen_ms, size_bytes)
                 VALUES (?1, ?2, 0, 60.0, ?3, 0, 'wolfBox', 1, 1000, 1000)",
                params![
                    format!("seg-{trip}"),
                    trip,
                    Self::video(hour, channels.chars().next().unwrap())
                ],
            )
            .unwrap();
        }

        /// Another 60s clip in an existing trip, named after its first
        /// file. Segment id `seg-<trip>-<minute>`.
        pub fn add_clip(&self, conn: &Connection, trip: &str, minute: u32, files: &[&str]) {
            for f in files {
                std::fs::write(self.0.join("Videos").join(f), b"x").unwrap();
            }
            conn.execute(
                "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, is_event,
                                       camera_kind, gps_supported, last_seen_ms, size_bytes)
                 VALUES (?1, ?2, ?3, 60.0, ?4, 0, 'wolfBox', 1, 1000, 1000)",
                params![
                    format!("seg-{trip}-{minute}"),
                    trip,
                    minute * 60_000,
                    format!("Videos/{}", files[0])
                ],
            )
            .unwrap();
        }

        /// Record what an existing timelapse shows, as concat-time ranges.
        pub fn set_shown(&self, conn: &Connection, trip: &str, channel: &str, ranges: &[(f64, f64)]) {
            let curve: Vec<_> = ranges
                .iter()
                .map(|&(concat_start, concat_end)| crate::timelapse::speed_curve::CurveSegment {
                    concat_start,
                    concat_end,
                    rate: 8,
                })
                .collect();
            conn.execute(
                "UPDATE timelapse_jobs SET speed_curve_json = ?3 WHERE trip_id = ?1 AND channel = ?2",
                params![trip, channel, crate::timelapse::speed_curve::serialize_curve(&curve)],
            )
            .unwrap();
        }

        pub fn add_done(&self, conn: &Connection, trip: &str, tier: &str, channel: &str) -> PathBuf {
            let rel = format!("Timelapses/{trip}_{tier}_{channel}.mp4");
            std::fs::write(self.0.join(&rel), b"x").unwrap();
            conn.execute(
                "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, output_path, created_at_ms,
                                             speed_curve_json)
                 VALUES (?1, ?2, ?3, 'done', ?4, 1,
                         '[{\"concatStart\":0,\"concatEnd\":60,\"rate\":8}]')",
                params![trip, tier, channel, rel],
            )
            .unwrap();
            self.0.join(rel)
        }

        pub fn add_all_done(&self, conn: &Connection, trip: &str, channels: &str) {
            for c in channels.chars() {
                for tier in TIERS {
                    self.add_done(conn, trip, tier.as_str(), &c.to_string());
                }
            }
        }

        pub fn video(hour: u32, channel: char) -> String {
            format!("Videos/2026_08_09_{hour:02}0000_00_{channel}.MP4")
        }
    }

    impl Drop for TestArchive {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::TestArchive;
    use super::*;
    use crate::db::open_in_memory;

    fn assess(conn: &Connection, a: &TestArchive, trip: &str) -> TripCoverage {
        assess_trips(conn, &a.0, &[trip.to_string()]).unwrap().remove(0)
    }

    fn check(conn: &Connection, a: &TestArchive, trips: &[&str], accept: bool) -> bool {
        let segs: Vec<String> = trips.iter().map(|t| format!("seg-{t}")).collect();
        ensure_originals_deletable(conn, &a.0, &segs, &HashMap::new(), accept).is_ok()
    }

    /// The 2026-12-21 data loss: one interior render finished, eight
    /// failed, and the originals were offered for deletion.
    #[test]
    fn one_finished_timelapse_does_not_make_a_trip_deletable() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "FIR");
        a.add_done(&conn, "t", "8x", "I");
        conn.execute(
            "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, created_at_ms)
             VALUES ('t', '8x', 'F', 'failed', 1)",
            [],
        )
        .unwrap();

        let c = assess(&conn, &a, "t");
        assert_eq!((c.expected, c.missing.len()), (9, 8));
        assert!(!check(&conn, &a, &["t"], false));
        assert!(check(&conn, &a, &["t"], true));
    }

    #[test]
    fn complete_trip_is_deletable() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "FIR");
        a.add_all_done(&conn, "t", "FIR");
        assert!(assess(&conn, &a, "t").is_complete());
        assert!(check(&conn, &a, &["t"], false));
    }

    #[test]
    fn cameras_that_never_recorded_are_not_expected() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        a.add_all_done(&conn, "t", "F");
        let c = assess(&conn, &a, "t");
        assert_eq!(c.expected, 3);
        assert!(c.is_complete());
    }

    /// 70mai, Wolfcam and Wolf Box cards keep each camera in its own folder.
    /// The other cameras must still be expected when such a card (or a copy
    /// of it) is opened in place.
    #[test]
    fn cameras_in_their_own_folders_are_expected() {
        for (front, rear) in [
            ("Front/NO20260809-040000-000352F.MP4", "Rear/NO20260809-040000-000352R.MP4"),
            ("Front/20260809040000_000001F.MP4", "Inside/20260809040000_000002I.MP4"),
            ("front_norm/2026_08_09_040000_00_F.MP4", "rear_norm/2026_08_09_040001_00_R.MP4"),
        ] {
            let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
            let conn = db.lock().unwrap();
            a.add_trip(&conn, "t", 4, "F");
            let videos = a.0.join("Videos");
            std::fs::remove_file(a.0.join(TestArchive::video(4, 'F'))).unwrap();
            for f in [front, rear] {
                std::fs::create_dir_all(videos.join(f).parent().unwrap()).unwrap();
                std::fs::write(videos.join(f), b"x").unwrap();
            }
            conn.execute("UPDATE segments SET master_path = ?1", [format!("Videos/{front}")])
                .unwrap();
            a.add_all_done(&conn, "t", "F");
            assert_eq!(assess(&conn, &a, "t").missing.len(), 3, "{rear}");
            assert!(!check(&conn, &a, &["t"], false), "{rear}");
        }
    }

    #[test]
    fn a_viofo_rear_file_named_5_seconds_later_is_expected() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        let a = TestArchive::new();
        a.add_trip(&conn, "T1", 10, "F");
        let pair = ["2026_0809_100100_003F.MP4", "2026_0809_100105_004R.MP4"];
        a.add_clip(&conn, "T1", 1, &pair);
        a.add_all_done(&conn, "T1", "F");
        a.set_shown(&conn, "T1", "F", &[(0.0, 120.0)]);

        let c = assess(&conn, &a, "T1");
        assert_eq!(c.missing.len(), TIERS.len());
        assert!(c.missing.iter().all(|m| m.channel == Channel::Rear));
        assert!(!check(&conn, &a, &["T1"], false));
    }

    #[test]
    fn mirror_cameras_are_expected() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        std::fs::remove_file(a.0.join(TestArchive::video(4, 'F'))).unwrap();
        let clip = |c: &str| format!("Videos/19068_20260809T040000_{c}_NRML_NP.mp4");
        for c in ["FR", "RR", "ML", "MR"] {
            std::fs::write(a.0.join(clip(c)), b"x").unwrap();
        }
        conn.execute("UPDATE segments SET master_path = ?1", [clip("FR")]).unwrap();
        a.add_all_done(&conn, "t", "FR");
        let c = assess(&conn, &a, "t");
        assert_eq!((c.expected, c.missing.len()), (12, 6));
        assert!(!check(&conn, &a, &["t"], false));

        for (tier, c) in TIERS.iter().flat_map(|t| [(t, "ML"), (t, "MR")]) {
            a.add_done(&conn, "t", tier.as_str(), c);
        }
        assert!(check(&conn, &a, &["t"], false));
    }

    /// A 4-camera format whose labels no timelapse can show.
    #[test]
    fn cameras_without_timelapses_keep_the_originals() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        std::fs::remove_file(a.0.join(TestArchive::video(4, 'F'))).unwrap();
        for c in ["A", "B"] {
            std::fs::write(a.0.join(format!("Videos/2026_08_09_040000_{c}.MP4")), b"x").unwrap();
        }
        conn.execute("UPDATE segments SET master_path = 'Videos/2026_08_09_040000_A.MP4'", [])
            .unwrap();
        a.add_all_done(&conn, "t", "F");
        assert_eq!(assess(&conn, &a, "t").unsupported, ["Channel A", "Channel B"]);
        assert!(!check(&conn, &a, &["t"], false));
        assert!(check(&conn, &a, &["t"], true));
    }

    #[test]
    fn files_in_folders_the_timelapses_skip_are_refused() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        a.add_all_done(&conn, "t", "F");
        let segs = ["seg-t".to_string()];
        let deletable = |other: &str, accept| {
            let files = HashMap::from([(
                segs[0].clone(),
                vec!["/card/one/a_F.MP4".to_string(), other.to_string()],
            )]);
            ensure_originals_deletable(&conn, &a.0, &segs, &files, accept).is_ok()
        };
        assert!(deletable("/card/one/a_R.MP4", false));
        assert!(!deletable("/card/two/a_R.MP4", false));
        assert!(deletable("/card/two/a_R.MP4", true));
    }

    #[test]
    fn finished_job_with_a_missing_file_counts_as_missing() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        a.add_done(&conn, "t", "8x", "F");
        a.add_done(&conn, "t", "16x", "F");
        std::fs::remove_file(a.add_done(&conn, "t", "60x", "F")).unwrap();
        assert_eq!(
            assess(&conn, &a, "t").missing,
            vec![MissingTimelapse { tier: Tier::Tier60x, channel: Channel::Front, outdated: false }]
        );
    }

    #[test]
    fn unreachable_originals_expect_every_camera() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "FIR");
        a.add_all_done(&conn, "t", "F");
        std::fs::remove_dir_all(a.0.join("Videos")).unwrap();
        assert_eq!(assess(&conn, &a, "t").missing.len(), 6);
    }

    #[test]
    fn one_incomplete_trip_blocks_a_mixed_selection() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "good", 4, "F");
        a.add_all_done(&conn, "good", "F");
        a.add_trip(&conn, "bad", 9, "F");
        assert!(check(&conn, &a, &["good"], false));
        assert!(!check(&conn, &a, &["good", "bad"], false));
    }

    #[test]
    fn unknown_segments_are_refused() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        assert!(!check(&conn, &a, &["ghost"], false));
    }

    fn outdated(c: &TripCoverage) -> String {
        assert!(c.missing.iter().all(|m| m.outdated));
        let mut s: Vec<_> = c.missing.iter().map(|m| m.channel.as_str()).collect();
        s.dedup();
        s.concat()
    }

    #[test]
    fn footage_added_after_the_timelapses_makes_them_outdated() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "FR");
        a.add_all_done(&conn, "t", "FR");
        a.add_clip(&conn, "t", 1, &["2026_08_09_040100_00_F.MP4", "2026_08_09_040101_00_R.MP4"]);
        assert_eq!(outdated(&assess(&conn, &a, "t")), "FR");
        assert!(!check(&conn, &a, &["t"], false));

        a.set_shown(&conn, "t", "F", &[(0.0, 120.0)]);
        a.set_shown(&conn, "t", "R", &[(0.0, 120.0)]);
        assert!(assess(&conn, &a, "t").is_complete());
    }

    #[test]
    fn only_the_camera_that_gained_a_file_is_outdated() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "FR");
        a.add_all_done(&conn, "t", "FR");
        a.add_clip(&conn, "t", 1, &["2026_08_09_040100_00_F.MP4"]);
        a.set_shown(&conn, "t", "F", &[(0.0, 120.0)]);
        // The rear camera was off for the last clip: a gap, not a loss.
        assert!(assess(&conn, &a, "t").is_complete());

        std::fs::write(a.0.join("Videos/2026_08_09_040100_00_R.MP4"), b"x").unwrap();
        assert_eq!(outdated(&assess(&conn, &a, "t")), "R");
    }

    /// Seen in a real archive: an import renamed a clip to `..._F_1.MP4`,
    /// which no longer matches the other files' camera, so the encoder
    /// skipped it.
    #[test]
    fn clip_no_camera_claims_is_expected_in_the_front_timelapse() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "FR");
        a.add_all_done(&conn, "t", "FR");
        a.add_clip(&conn, "t", 1, &["2026_08_09_040100_00_F_1.MP4"]);
        assert_eq!(outdated(&assess(&conn, &a, "t")), "F");
    }

    #[test]
    fn deleted_originals_do_not_hide_added_footage() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        a.add_clip(&conn, "t", 1, &["2026_08_09_040100_00_F.MP4"]);
        a.add_all_done(&conn, "t", "F");
        a.set_shown(&conn, "t", "F", &[(0.0, 120.0)]);
        conn.execute(
            "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = 'seg-t'",
            [],
        )
        .unwrap();
        assert!(assess(&conn, &a, "t").is_complete());

        a.add_clip(&conn, "t", 2, &["2026_08_09_040200_00_F.MP4"]);
        assert_eq!(outdated(&assess(&conn, &a, "t")), "F");
    }

    /// The curve then ends where the trip does, but skips the added clip.
    #[test]
    fn deleted_originals_do_not_hide_footage_added_before_them() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        a.add_clip(&conn, "t", 1, &["2026_08_09_040100_00_F.MP4"]);
        a.add_all_done(&conn, "t", "F");
        a.set_shown(&conn, "t", "F", &[(0.0, 120.0)]);
        conn.execute(
            "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = 'seg-t'",
            [],
        )
        .unwrap();
        a.add_clip(&conn, "t", 2, &["2026_08_09_035900_00_F.MP4"]);
        a.set_shown(&conn, "t", "F", &[(60.0, 180.0)]);
        assert_eq!(outdated(&assess(&conn, &a, "t")), "F");
    }

    #[test]
    fn timelapse_without_a_readable_curve_is_not_trusted() {
        let (db, a) = (open_in_memory().unwrap(), TestArchive::new());
        let conn = db.lock().unwrap();
        a.add_trip(&conn, "t", 4, "F");
        a.add_all_done(&conn, "t", "F");
        conn.execute("UPDATE timelapse_jobs SET speed_curve_json = NULL", []).unwrap();
        assert_eq!(outdated(&assess(&conn, &a, "t")), "F");
    }
}
