//! Decides whether a trip's timelapses are complete enough that its
//! originals can be deleted without losing a camera or speed for good.
//!
//! This is the single definition behind the "reclaimable" list, the
//! delete dialogs, and the delete command itself. Having *a* finished
//! timelapse is not enough: a trip with only its interior 8x render done
//! would lose all front and rear footage.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::db::timelapse_jobs::STATUS_DONE;
use crate::error::AppError;
use crate::scan::grouping::{find_sibling_in_listing, read_and_parse_listing, ListingEntry};
use crate::timelapse::types::{Channel, Tier};

const TIERS: [Tier; 3] = [Tier::Tier8x, Tier::Tier16x, Tier::Tier60x];
const CHANNELS: [Channel; 3] = [Channel::Front, Channel::Interior, Channel::Rear];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingTimelapse {
    pub tier: Tier,
    pub channel: Channel,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TripCoverage {
    pub trip_id: String,
    /// Timelapses the trip should have: every tier for every camera that
    /// recorded.
    pub expected: usize,
    /// Expected timelapses that aren't finished, or whose file is gone.
    pub missing: Vec<MissingTimelapse>,
}

impl TripCoverage {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// Directory listings shared across lookups, so assessing many trips
/// reads each folder once. `None` = the folder couldn't be read.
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

fn assess_trip(
    conn: &Connection,
    archive_root: &Path,
    trip_id: &str,
    listings: &mut Listings,
) -> Result<TripCoverage, AppError> {
    let mut done: Vec<(String, String)> = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT tier, channel, output_path FROM timelapse_jobs
         WHERE trip_id = ?1 AND status = ?2 AND output_path IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![trip_id, STATUS_DONE], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
    })?;
    for row in rows {
        let (tier, channel, rel) = row?;
        if crate::paths::from_archive_relative(&rel, archive_root).exists() {
            done.push((tier, channel));
        }
    }
    let is_done = |tier: Tier, channel: Channel| {
        done.iter()
            .any(|(t, c)| t == tier.as_str() && c == channel.as_str())
    };

    let mut stmt = conn
        .prepare("SELECT master_path FROM segments WHERE trip_id = ?1 AND is_tombstone = 0")?;
    let masters = stmt
        .query_map([trip_id], |r| r.get::<_, String>(0))?
        .map(|r| r.map(|rel| crate::paths::from_archive_relative(&rel, archive_root)))
        .collect::<Result<Vec<_>, _>>()?;

    let mut expected = 0;
    let mut missing = Vec::new();
    for channel in recorded_channels(&masters, listings)? {
        for tier in TIERS {
            expected += 1;
            if !is_done(tier, channel) {
                missing.push(MissingTimelapse { tier, channel });
            }
        }
    }
    Ok(TripCoverage {
        trip_id: trip_id.to_string(),
        expected,
        missing,
    })
}

/// Cameras with at least one file in the trip. Errs toward expecting
/// more: if the originals can't be seen at all we can't rule any camera
/// out, and unrecognized filenames still mean a front timelapse.
fn recorded_channels(
    masters: &[PathBuf],
    listings: &mut Listings,
) -> Result<Vec<Channel>, AppError> {
    if !masters.iter().any(|m| m.exists()) {
        return Ok(CHANNELS.to_vec());
    }
    let mut out = Vec::new();
    for channel in CHANNELS {
        for master in masters {
            let Some(parent) = master.parent() else { continue };
            let listing = listings
                .entry(parent.to_path_buf())
                .or_insert_with(|| read_and_parse_listing(parent).ok());
            let Some(listing) = listing else { continue };
            if find_sibling_in_listing(master, channel.label(), listing)?.is_some() {
                out.push(channel);
                break;
            }
        }
    }
    if out.is_empty() {
        out.push(Channel::Front);
    }
    Ok(out)
}

/// Refuse to delete originals from a trip whose timelapses are
/// incomplete unless the user explicitly accepted losing the footage.
pub fn ensure_originals_deletable(
    conn: &Connection,
    archive_root: &Path,
    segment_ids: &[String],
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
    let trip_ids: Vec<String> = trip_ids.into_iter().collect();
    let incomplete: Vec<String> = assess_trips(conn, archive_root, &trip_ids)?
        .iter()
        .filter(|c| !c.is_complete())
        .map(|c| format!("{} of {} missing", c.missing.len(), c.expected))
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

        pub fn add_done(&self, conn: &Connection, trip: &str, tier: &str, channel: &str) -> PathBuf {
            let rel = format!("Timelapses/{trip}_{tier}_{channel}.mp4");
            std::fs::write(self.0.join(&rel), b"x").unwrap();
            conn.execute(
                "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, output_path, created_at_ms)
                 VALUES (?1, ?2, ?3, 'done', ?4, 1)",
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

        fn video(hour: u32, channel: char) -> String {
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
        ensure_originals_deletable(conn, &a.0, &segs, accept).is_ok()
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
            vec![MissingTimelapse { tier: Tier::Tier60x, channel: Channel::Front }]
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
}
