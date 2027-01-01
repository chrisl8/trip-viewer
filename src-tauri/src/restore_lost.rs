//! Brings back what versions 0.4.0 to 0.9.1 lost when they updated a library
//! from 0.2 or 0.3.
//!
//! A clip's id comes from the camera that started first, but those versions
//! worked it out from the front camera. Where another one started earlier, the
//! next scan didn't recognize the clip and deleted it with its tags, and the
//! trip's timelapses stayed behind if it was the first clip. Merges by hand
//! weren't updated at all, so merged trips came apart.
//!
//! Those versions kept the old database as [`BACKUP`]. This runs once before a
//! scan, then renames it. It only touches what the bug did:
//!
//! - The user's tags, on clips that had the wrong id. Tags missing from other
//!   clips were removed by the user. The app's own tags come back with "Scan".
//! - A trip that came apart or lost its timelapses, if nothing about it changed
//!   since. Otherwise it stays as the user has it now.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::db::{manual_trip_merges, DbHandle};
use crate::error::AppError;
use crate::migration_v2::{new_ids, NewIds, LEGACY_BACKUP};
use crate::model::derive_segment_id;
use crate::timelapse::worker::{discover_library_root, DiscoveredRoot};

const BACKUP: &str = "tripviewer-before-0.4.db";

static RUNNING: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, PartialEq)]
pub struct Restored {
    pub tags: usize,
    /// Ids of the trips that were put together again.
    pub trips: Vec<String>,
}

/// Returns `None` if there is nothing to do for this library.
pub fn run(app_data_dir: &Path, db: &DbHandle) -> Result<Option<Restored>, AppError> {
    let backup = app_data_dir.join(BACKUP);
    if !backup.exists() {
        return Ok(None);
    }
    let _one = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if !backup.exists() || !belongs_to(&backup, db.archive_root())? {
        return Ok(None);
    }

    // Work on a copy, because opening it updates its tables to this version.
    let copy = app_data_dir.join("tripviewer-restoring.db");
    remove_db(&copy);
    std::fs::copy(&backup, &copy)?;
    let done = restore(&copy, db);
    remove_db(&copy);
    let done = done?;

    std::fs::rename(&backup, app_data_dir.join(LEGACY_BACKUP))?;
    for trip in &done.trips {
        if let Err(e) = crate::timelapse::cleanup::backfill_one_trip(db, trip) {
            eprintln!("[restore] couldn't save the route of a trip: {e}");
        }
    }
    eprintln!("[restore] brought back {} tag(s) and {} trip(s)", done.tags, done.trips.len());
    Ok(Some(done))
}

fn remove_db(path: &Path) {
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!("{}{end}", path.display())));
    }
}

fn belongs_to(backup: &Path, archive_root: &Path) -> Result<bool, AppError> {
    let conn = Connection::open(backup)?;
    Ok(match discover_library_root(&conn) {
        Ok(DiscoveredRoot::Library(p) | DiscoveredRoot::SegmentParent(p)) => {
            dunce::canonicalize(p).is_ok_and(|p| p == archive_root)
        }
        Err(_) => false,
    })
}

fn restore(old: &Path, db: &DbHandle) -> Result<Restored, AppError> {
    let old = crate::db::open_at_path(old, db.archive_root())?;
    let old = old.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    let ids = new_ids(&old, &db.archive_root().to_string_lossy())?;
    let old_clips = query(&old, "SELECT id, trip_id, start_time_ms FROM segments", |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
    })?;

    // The clips that got the wrong id.
    let mut hit: HashSet<&str> = HashSet::new();
    for (id, _, start_ms) in &old_clips {
        let Some((new, path)) = ids.clips.get(id) else { continue };
        let start = chrono::DateTime::from_timestamp_millis(*start_ms).map(|t| t.naive_utc());
        if start.is_some_and(|start| derive_segment_id(path, start).to_string() != *new) {
            hit.insert(id);
        }
    }

    let mut conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    let tx = conn.transaction()?;
    let mut done = Restored { tags: restore_tags(&old, &tx, &ids, &hit)?, trips: Vec::new() };

    let merges = manual_trip_merges::list_merges(&old)?;
    let mut trips: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, trip, _) in &old_clips {
        trips.entry(trip).or_default().push(id);
    }
    for (trip, clips) in trips {
        let absorbed: Vec<&String> =
            merges.iter().filter(|(_, into)| *into == trip).map(|(from, _)| from).collect();
        let affected = !absorbed.is_empty() || clips.iter().any(|c| hit.contains(c));
        if affected {
            done.trips.extend(restore_trip(&old, &tx, &ids, trip, &clips, &absorbed)?);
        }
    }
    tx.commit()?;
    Ok(done)
}

fn query<T>(
    conn: &Connection,
    sql: &str,
    row: impl Fn(&rusqlite::Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>, AppError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| row(r))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn restore_tags(
    old: &Connection,
    now: &Connection,
    ids: &NewIds,
    hit: &HashSet<&str>,
) -> Result<usize, AppError> {
    let mut restored = 0;
    for mut tag in crate::db::tags::all_tags(old)? {
        let Some(clip) = tag.segment_id.as_deref().filter(|c| hit.contains(c)) else { continue };
        if tag.source != crate::tags::TagSource::User {
            continue;
        }
        let new = &ids.clips[clip].0;
        // Not if the clip was deleted, or the user already tagged it again.
        let wanted: bool = now.query_row(
            "SELECT EXISTS (SELECT 1 FROM segments WHERE id = ?1 AND is_tombstone = 0)
                AND NOT EXISTS (SELECT 1 FROM tags
                                WHERE segment_id = ?1 AND name = ?2 AND source = 'user')",
            params![new, tag.name],
            |r| r.get(0),
        )?;
        if wanted {
            tag.segment_id = Some(new.clone());
            crate::db::tags::insert_tag(now, &tag)?;
            restored += 1;
        }
    }
    Ok(restored)
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Puts a trip's clips and timelapses together again. Returns its id if that was
/// needed and possible.
fn restore_trip(
    old: &Connection,
    now: &Connection,
    ids: &NewIds,
    trip: &str,
    clips: &[&str],
    absorbed: &[&String],
) -> Result<Option<String>, AppError> {
    let Some(id) = ids.trips.get(trip).cloned() else { return Ok(None) };
    let clip_now = |clip: &str| -> Result<Option<String>, AppError> {
        let Some((new, _)) = ids.clips.get(clip) else { return Ok(None) };
        let sql = "SELECT trip_id FROM segments WHERE id = ?1 AND is_tombstone = 0";
        Ok(now.query_row(sql, [new], |r| r.get(0)).optional()?)
    };
    // Everything has to be there still, in trips that hold nothing else. Not if
    // originals were deleted: the saved route may be the only one then.
    let mut parts: BTreeSet<String> = BTreeSet::new();
    for clip in clips {
        let Some(part) = clip_now(clip)? else { return Ok(None) };
        parts.insert(part);
    }
    let mut held: i64 = 0;
    for part in &parts {
        let sql = "SELECT COUNT(*) FROM segments WHERE trip_id = ?1";
        held += now.query_row(sql, [part], |r| r.get::<_, i64>(0))?;
    }
    if held != clips.len() as i64 {
        return Ok(None);
    }

    // The trip's timelapses kept their file names. Others were made since.
    let files: HashSet<String> = query(
        old,
        "SELECT trip_id, output_path FROM timelapse_jobs WHERE output_path IS NOT NULL",
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )?
    .into_iter()
    .filter(|(owner, _)| owner == trip)
    .map(|(_, path)| file_name(&path).to_string())
    .collect();
    let jobs = query(now, "SELECT trip_id, tier, channel, status, output_path FROM timelapse_jobs", |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;
    let is_ours = |path: &Option<String>| path.as_deref().is_some_and(|p| files.contains(file_name(p)));
    let ours: Vec<_> = jobs.iter().filter(|job| is_ours(&job.4)).collect();
    if jobs.iter().any(|job| {
        parts.contains(&job.0) && !is_ours(&job.4) && matches!(job.3.as_str(), "done" | "running")
    }) {
        return Ok(None);
    }
    // Merged differently since then.
    let merges = manual_trip_merges::list_merges(now)?;
    let absorbed: Vec<(&str, String)> = absorbed
        .iter()
        .filter_map(|from| Some((from.as_str(), ids.trips.get(*from)?.clone())))
        .filter(|(_, from)| *from != id)
        .collect();
    if merges.contains_key(&id) || absorbed.iter().any(|(_, from)| merges.get(from).is_some_and(|m| *m != id)) {
        return Ok(None);
    }
    let whole = parts.len() == 1 && parts.contains(&id);
    if whole && ours.iter().all(|job| job.0 == id) {
        return Ok(None);
    }

    let parse = |s: &str| Uuid::parse_str(s).map_err(|e| AppError::Internal(format!("invalid uuid {s}: {e}")));
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (old_id, from) in &absorbed {
        now.execute("DELETE FROM manual_trip_merges WHERE absorbed_trip_id = ?1", [old_id])?;
        manual_trip_merges::insert_merge(now, parse(&id)?, parse(from)?, now_ms)?;
    }
    now.execute(
        "INSERT OR IGNORE INTO trips (id, start_time_ms, end_time_ms, last_seen_ms)
         SELECT ?1, start_time_ms, end_time_ms, last_seen_ms FROM trips WHERE id = ?2",
        params![id, parts.first()],
    )?;
    // The clips too, or the next scan would think the other parts are new, and
    // move the timelapses to make room for them.
    for clip in clips {
        now.execute("UPDATE segments SET trip_id = ?1 WHERE id = ?2", params![id, ids.clips[*clip].0])?;
    }
    for (owner, tier, channel, ..) in ours.iter().filter(|job| job.0 != id) {
        // Only an unfinished one can be in the way.
        now.execute(
            "DELETE FROM timelapse_jobs WHERE trip_id = ?1 AND tier = ?2 AND channel = ?3",
            params![id, tier, channel],
        )?;
        now.execute(
            "UPDATE timelapse_jobs SET trip_id = ?1 WHERE trip_id = ?2 AND tier = ?3 AND channel = ?4",
            params![id, owner, tier, channel],
        )?;
    }
    // Entries that are empty now. Their routes and place tags cover only a part
    // or belong to this trip, and both are made again from the clips.
    let left: BTreeSet<&String> = parts.iter().chain(ours.iter().map(|job| &job.0)).filter(|t| **t != id).collect();
    for part in left {
        let empty: bool = now.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM segments WHERE trip_id = ?1)
                AND NOT EXISTS (SELECT 1 FROM timelapse_jobs WHERE trip_id = ?1 AND status = 'done')",
            [part],
            |r| r.get(0),
        )?;
        if empty {
            for sql in [
                "DELETE FROM timelapse_jobs WHERE trip_id = ?1",
                "DELETE FROM tags WHERE trip_id = ?1",
                "DELETE FROM trip_gps WHERE trip_id = ?1",
                "DELETE FROM trips WHERE id = ?1",
            ] {
                now.execute(sql, [part])?;
            }
        }
    }
    // It may cover only one part. `run` saves it again.
    now.execute("DELETE FROM trip_gps WHERE trip_id = ?1", [&id])?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::derive_trip_id;

    struct Library {
        _tmp: tempfile::TempDir,
        app: PathBuf,
        root: PathBuf,
        db: DbHandle,
    }

    const TIMELAPSE: &str = "Timelapses/old_60x_I.mp4";

    /// A library that 0.3 made and 0.9.1 updated. Three clips, an hour between
    /// them. The rear camera started the first two before the front one. All
    /// were tagged and merged into one trip, which has a timelapse.
    fn damaged() -> Library {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap().join("lib");
        let app = tmp.path().join("appdata");
        let videos = root.join("Videos");
        std::fs::create_dir_all(&videos).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        let clips = [("100000_00_R", "100001_00_F"), ("110000_00_R", "110001_00_F"), ("120000_00_F", "120000_00_F")];
        let path = |name: &str| videos.join(format!("2026_01_02_{name}.MP4")).to_string_lossy().into_owned();
        for (first, front) in clips {
            std::fs::write(path(first), b"").unwrap();
            std::fs::write(path(front), b"").unwrap();
        }

        let old = crate::db::open_at_path(&app.join(BACKUP), &root).unwrap();
        let wrong = {
            let c = old.lock().unwrap();
            let mut trips = Vec::new();
            for (i, (first, front)) in clips.iter().enumerate() {
                let start = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap().and_hms_opt(10 + i as u32, 0, 0).unwrap();
                let id = derive_segment_id(&path(first), start);
                trips.push(derive_trip_id(id).to_string());
                c.execute(
                    "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, last_seen_ms)
                     VALUES (?1, ?2, ?3, 60.0, ?4, 0)",
                    params![id.to_string(), trips[0], start.and_utc().timestamp_millis(), path(front)],
                )
                .unwrap();
                c.execute(
                    "INSERT INTO tags (segment_id, name, category, source, note, created_ms)
                     VALUES (?1, 'keep', 'user', 'user', 'mine', 7)",
                    [id.to_string()],
                )
                .unwrap();
            }
            c.execute("INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms) VALUES (?1, 1000, 2000, 0)", [&trips[0]]).unwrap();
            for other in &trips[1..] {
                c.execute("INSERT INTO manual_trip_merges VALUES (?1, ?2, 0)", params![other, trips[0]]).unwrap();
            }
            add_job(&c, &trips[0], TIMELAPSE);
            (trips[1].clone(), trips[2].clone())
        };

        let db = crate::db::open(&root).unwrap();
        {
            let mut c = db.lock().unwrap();
            let found = crate::scan::scan_folder_sync(&root, &root).unwrap().trips;
            crate::db::segments::persist_and_gc(&mut c, &found, 5000, &root).unwrap();
            // The old trip's entry got an id that no clip gives.
            let lost = Uuid::from_u128(1).to_string();
            c.execute("INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms) VALUES (?1, 1000, 2000, 0)", [&lost]).unwrap();
            add_job(&c, &lost, TIMELAPSE);
            for other in [&wrong.0, &wrong.1] {
                c.execute("INSERT INTO manual_trip_merges VALUES (?1, ?2, 0)", params![other, lost]).unwrap();
            }
        }
        Library { _tmp: tmp, app, root, db }
    }

    fn add_job(c: &Connection, trip: &str, path: &str) {
        c.execute(
            "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, output_path, created_at_ms)
             VALUES (?1, '60x', 'I', 'done', ?2, 0)",
            [trip, path],
        )
        .unwrap();
    }

    impl Library {
        fn count(&self, sql: &str) -> i64 {
            self.db.lock().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
        }

        fn execute(&self, sql: &str) {
            self.db.lock().unwrap().execute_batch(sql).unwrap();
        }

        fn scan(&self) {
            let found = crate::scan::scan_folder_sync(&self.root, &self.root).unwrap().trips;
            let mut c = self.db.lock().unwrap();
            crate::db::segments::persist_and_gc(&mut c, &found, 6000, &self.root).unwrap();
        }

        fn tags(&self) -> i64 {
            self.count("SELECT COUNT(*) FROM tags t JOIN segments s ON s.id = t.segment_id WHERE note = 'mine'")
        }

        fn trips(&self) -> i64 {
            self.count("SELECT COUNT(DISTINCT trip_id) FROM segments")
        }
    }

    #[test]
    fn brings_back_tags_merges_and_timelapses_once() {
        let lib = damaged();
        assert_eq!((lib.tags(), lib.trips()), (0, 3));
        let done = run(&lib.app, &lib.db).unwrap().unwrap();
        assert_eq!((done.tags, done.trips.len()), (2, 1));
        for _ in 0..2 {
            // Not the third one: its id was right, so the user removed its tag.
            assert_eq!((lib.tags(), lib.trips()), (2, 1));
            assert_eq!(lib.count("SELECT COUNT(*) FROM trips"), 1);
            assert_eq!(
                lib.count("SELECT COUNT(*) FROM timelapse_jobs j JOIN segments s ON s.trip_id = j.trip_id"),
                3
            );
            lib.scan();
        }
        assert!(!lib.app.join(BACKUP).exists() && lib.app.join(LEGACY_BACKUP).exists());
        assert_eq!(std::fs::read_dir(&lib.app).unwrap().count(), 1, "no copies left behind");

        lib.execute("DELETE FROM tags");
        assert_eq!(run(&lib.app, &lib.db).unwrap(), None);
        assert_eq!(lib.tags(), 0);
    }

    #[test]
    fn keeps_what_the_user_did_since() {
        // Tagged again, made a new timelapse of a part.
        let lib = damaged();
        lib.execute(
            "INSERT INTO tags (segment_id, name, category, source, created_ms)
             SELECT id, 'keep', 'user', 'user', 9 FROM segments ORDER BY start_time_ms LIMIT 1;",
        );
        let part = lib.db.lock().unwrap()
            .query_row("SELECT trip_id FROM segments LIMIT 1", [], |r| r.get::<_, String>(0)).unwrap();
        add_job(&lib.db.lock().unwrap(), &part, "Timelapses/new_60x_I.mp4");
        let done = run(&lib.app, &lib.db).unwrap().unwrap();
        assert_eq!((done.tags, done.trips.len()), (1, 0));
        assert_eq!(lib.trips(), 3);
        assert_eq!(lib.count("SELECT COUNT(*) FROM timelapse_jobs"), 2);
    }

    #[test]
    fn leaves_trips_with_deleted_originals_alone() {
        let lib = damaged();
        lib.execute(
            "UPDATE segments SET is_tombstone = 1, master_path = '' WHERE id = (SELECT id FROM segments ORDER BY start_time_ms LIMIT 1);
             INSERT INTO trip_gps SELECT trip_id, '[]', 0, 1, 0 FROM segments WHERE is_tombstone = 1;",
        );
        let done = run(&lib.app, &lib.db).unwrap().unwrap();
        assert_eq!((done.tags, done.trips.len()), (1, 0));
        assert_eq!(lib.count("SELECT COUNT(*) FROM trip_gps"), 1);
    }

    #[test]
    fn waits_for_the_library_it_belongs_to() {
        let lib = damaged();
        let other = lib.root.parent().unwrap().join("other");
        std::fs::create_dir_all(other.join("Videos")).unwrap();
        assert_eq!(run(&lib.app, &crate::db::open(&other).unwrap()).unwrap(), None);
        assert!(lib.app.join(BACKUP).exists());
        assert!(run(&lib.app, &lib.db).unwrap().is_some());
    }
}
