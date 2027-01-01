//! Place tags for footage whose original clips are gone. The Places scan
//! tags clips, so a trip that only has timelapses left has nothing for it to
//! read. Its saved route (`trip_gps`) is still there, so the places it passes
//! are tagged on the trip itself instead (`trip_id` set, `segment_id` NULL).
//!
//! A place that one of the trip's remaining clips is already tagged with is
//! left out. Trips that still have all their clips never get these tags.

use rusqlite::{params, Connection};

use crate::db;
use crate::db::places::Place;
use crate::error::AppError;
use crate::scans::gps_place::{matching_places, place_tag, SCAN_ID};

/// Trips with a saved route that are missing some or all of their clips.
/// Trips that already have tags of this kind are included, so the tags are
/// updated after a merge and dropped once the clips are back.
pub fn trips_to_tag(conn: &Connection) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT t.id,
                EXISTS (SELECT 1 FROM segments s
                        WHERE s.trip_id = t.id AND s.is_tombstone = 0) AS has_clips
         FROM trips t
         WHERE EXISTS (SELECT 1 FROM trip_gps g WHERE g.trip_id = t.id)
           AND (has_clips
                OR EXISTS (SELECT 1 FROM timelapse_jobs j WHERE j.trip_id = t.id))
           AND (NOT has_clips
                OR EXISTS (SELECT 1 FROM segments s
                           WHERE s.trip_id = t.id AND s.is_tombstone = 1)
                OR EXISTS (SELECT 1 FROM tags g
                           WHERE g.trip_id = t.id AND g.segment_id IS NULL
                             AND g.scan_id = ?1))
         ORDER BY t.start_time_ms",
    )?;
    let ids = stmt
        .query_map(params![SCAN_ID], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Replace the trip's own place tags with what its saved route shows now.
/// Without a usable route the existing tags are kept: they may be the only
/// record left. Run inside a transaction. Returns the number of tags added.
pub fn retag_trip(conn: &Connection, trip_id: &str, places: &[Place]) -> Result<usize, AppError> {
    let points = db::trip_gps::load(conn, trip_id)?.unwrap_or_default();
    if !points.iter().any(|p| p.fix_ok) {
        return Ok(0);
    }
    conn.execute(
        "DELETE FROM tags WHERE trip_id = ?1 AND segment_id IS NULL AND scan_id = ?2",
        params![trip_id, SCAN_ID],
    )?;
    let mut added = 0;
    for place in matching_places(&points, places) {
        let tag = place_tag(place, None, Some(trip_id.to_string()));
        let on_a_clip: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM tags g JOIN segments s ON s.id = g.segment_id
                            WHERE s.trip_id = ?1 AND s.is_tombstone = 0 AND g.name = ?2)",
            params![trip_id, tag.name],
            |r| r.get(0),
        )?;
        if !on_a_clip {
            db::tags::insert_tag(conn, &tag)?;
            added += 1;
        }
    }
    Ok(added)
}

/// Copy a clip's place tags to its trip, for when the clip is about to be
/// deleted.
pub fn keep_clip_places(
    conn: &Connection,
    trip_id: &str,
    segment_id: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO tags (trip_id, name, category, source, scan_id, scan_version,
                           metadata_json, created_ms)
         SELECT ?1, name, category, source, scan_id, scan_version, metadata_json, created_ms
         FROM tags c
         WHERE c.segment_id = ?2 AND c.scan_id = ?3
           AND NOT EXISTS (SELECT 1 FROM tags t
                           WHERE t.trip_id = ?1 AND t.segment_id IS NULL AND t.name = c.name)",
        params![trip_id, segment_id, SCAN_ID],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;
    use crate::model::GpsPoint;

    fn point(lat: f64) -> GpsPoint {
        GpsPoint {
            t_offset_s: 0.0,
            lat,
            lon: 10.0,
            speed_mps: 0.0,
            heading_deg: 0.0,
            altitude_m: 0.0,
            fix_ok: true,
        }
    }

    fn seed(conn: &Connection, trip: &str, clips: &[(&str, bool)], route: Option<&[GpsPoint]>) {
        conn.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms) VALUES (?1, 0, 1, 0)",
            [trip],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, created_at_ms)
             VALUES (?1, '8x', 'F', 'done', 0)",
            [trip],
        )
        .unwrap();
        for (id, tombstone) in clips {
            conn.execute(
                "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path,
                                       last_seen_ms, is_tombstone)
                 VALUES (?1, ?2, 0, 1, '', 0, ?3)",
                params![id, trip, tombstone],
            )
            .unwrap();
        }
        if let Some(points) = route {
            db::trip_gps::upsert(conn, trip, points, 1).unwrap();
        }
    }

    fn trip_tags(conn: &Connection, trip: &str) -> Vec<String> {
        let mut names: Vec<String> = db::tags::tags_for_trip(conn, trip)
            .unwrap()
            .into_iter()
            .filter(|t| t.segment_id.is_none())
            .map(|t| t.name)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_trips_missing_clips_are_tagged() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        let route = [point(1.0)];
        seed(&conn, "archived", &[], Some(&route));
        seed(&conn, "partial", &[("p1", false), ("p2", true)], Some(&route));
        seed(&conn, "whole", &[("w1", false)], Some(&route));
        seed(&conn, "no-route", &[], None);
        let mut ids = trips_to_tag(&conn).unwrap();
        ids.sort();
        assert_eq!(ids, ["archived", "partial"]);
    }

    #[test]
    fn retagging_follows_the_places_and_skips_ones_on_clips() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        seed(&conn, "t", &[("clip", false), ("gone", true)], Some(&[point(1.0), point(2.0)]));
        for (name, lat) in [("one", 1.0), ("two", 2.0), ("far", 5.0)] {
            db::places::insert_place(&conn, name, lat, 10.0, 100.0).unwrap();
        }
        let places = db::places::list_places(&conn).unwrap();
        for _ in 0..2 {
            assert_eq!(retag_trip(&conn, "t", &places).unwrap(), 2);
            assert_eq!(trip_tags(&conn, "t"), ["place_1", "place_2"]);
        }
        assert_eq!(db::tags::all_trip_tag_counts(&conn).unwrap()["t"]["place_1"], 1);

        let on_clip = place_tag(&places[0], Some("clip".into()), None);
        db::tags::insert_tag(&conn, &on_clip).unwrap();
        retag_trip(&conn, "t", &places).unwrap();
        assert_eq!(trip_tags(&conn, "t"), ["place_2"]);

        db::places::update_place(&conn, 2, "two", 7.0, 10.0, 100.0).unwrap();
        retag_trip(&conn, "t", &db::places::list_places(&conn).unwrap()).unwrap();
        assert!(trip_tags(&conn, "t").is_empty());
    }

    #[test]
    fn tags_kept_from_clips_survive_when_there_is_no_route() {
        let db = open_in_memory().unwrap();
        let conn = db.lock().unwrap();
        seed(&conn, "t", &[("a", false), ("b", false)], None);
        db::places::insert_place(&conn, "one", 1.0, 10.0, 100.0).unwrap();
        let places = db::places::list_places(&conn).unwrap();
        for clip in ["a", "b"] {
            db::tags::insert_tag(&conn, &place_tag(&places[0], Some(clip.into()), None)).unwrap();
            keep_clip_places(&conn, "t", clip).unwrap();
        }
        retag_trip(&conn, "t", &[]).unwrap();
        assert_eq!(trip_tags(&conn, "t"), ["place_1"]);
    }
}
