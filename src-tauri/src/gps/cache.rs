//! Per-clip cache of decoded GPS, so a slow drive is read only once.
//!
//! Finding the GPS in a clip takes many small reads, which is minutes for a
//! long trip on a USB hard drive. The decoded points are kept in
//! `<archive>/.tripviewer/gps_cache.db`. It is only a cache: it holds nothing
//! that can't be read again, any failure means reading the clip instead, and
//! it is safe to delete.
//!
//! An entry counts only while the clip's size and modified time are the same
//! and it came from the current decoder. Only complete reads are stored, one
//! clip at a time, so an interrupted read carries on where it stopped.

use super::viofo::TimedGpsPoint;
use super::{Decoded, GPS_PARSER_VERSION};
use crate::model::GpsPoint;
use crate::scan::naming::CameraKind;
use chrono::DateTime;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

/// Bump when a decoder's output changes without a `GPS_PARSER_VERSION` bump.
const CACHE_VERSION: i32 = 2;

static OPEN: Mutex<Option<(PathBuf, Connection)>> = Mutex::new(None);

/// What identifies the clip's content. Take it before reading the clip, so a
/// change during the read doesn't go unnoticed.
pub(super) struct Key {
    root: PathBuf,
    path: String,
    size: i64,
    modified_ms: i64,
    decoder: String,
}

/// `None` when the clip can't be cached, such as outside an archive.
pub(super) fn key(clip: &Path, kind: CameraKind) -> Option<Key> {
    let root = clip
        .ancestors()
        .skip(1)
        .find(|dir| dir.join(".tripviewer/tripviewer.db").is_file())?;
    let meta = std::fs::metadata(clip).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(Key {
        path: crate::paths::to_archive_relative(clip, root).ok()?,
        root: root.to_path_buf(),
        size: meta.len() as i64,
        modified_ms: modified.as_millis() as i64,
        decoder: format!("{kind:?}/{GPS_PARSER_VERSION}.{CACHE_VERSION}"),
    })
}

pub(super) fn get(key: &Key) -> Option<Decoded> {
    let bytes = with_db(&key.root, |db| {
        db.query_row(
            "SELECT points FROM clips
             WHERE path = ?1 AND size = ?2 AND modified_ms = ?3 AND decoder = ?4",
            params![key.path, key.size, key.modified_ms, key.decoder],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()
    })??;
    decode(&bytes)
}

pub(super) fn put(key: &Key, points: &Decoded) {
    with_db(&key.root, |db| {
        db.execute(
            "INSERT OR REPLACE INTO clips (path, size, modified_ms, decoder, points)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![key.path, key.size, key.modified_ms, key.decoder, encode(points)],
        )
    });
}

/// Forget clips that are no longer in the archive.
pub(crate) fn prune<'a>(root: &Path, clips: impl Iterator<Item = &'a str>) {
    if !db_file(root).is_file() {
        return;
    }
    let keep: HashSet<String> = clips
        .filter_map(|c| crate::paths::to_archive_relative(Path::new(c), root).ok())
        .collect();
    with_db(root, |db| {
        let known: Vec<String> = db
            .prepare("SELECT path FROM clips")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let tx = db.unchecked_transaction()?;
        for path in known.iter().filter(|p| !keep.contains(*p)) {
            tx.execute("DELETE FROM clips WHERE path = ?1", [path])?;
        }
        tx.commit()
    });
}

/// Let go of the file, so the archive's drive can be ejected.
pub(crate) fn close() {
    if let Ok(mut open) = OPEN.lock() {
        *open = None;
    }
}

fn db_file(root: &Path) -> PathBuf {
    root.join(".tripviewer").join("gps_cache.db")
}

fn with_db<T>(root: &Path, run: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
    let mut open = OPEN.lock().ok()?;
    if open.as_ref().is_none_or(|(r, _)| r != root) {
        *open = None;
        let db = open_db(root)
            .or_else(|e| {
                discard_if_damaged(root, &e);
                open_db(root)
            })
            .map_err(|e| eprintln!("[gps] cache unavailable: {e}"))
            .ok()?;
        *open = Some((root.to_path_buf(), db));
    }
    match run(&open.as_ref()?.1) {
        Ok(value) => Some(value),
        Err(e) => {
            eprintln!("[gps] cache: {e}");
            *open = None;
            discard_if_damaged(root, &e);
            None
        }
    }
}

fn open_db(root: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(db_file(root))?;
    // With a write-ahead log, saving a clip doesn't wait for the disk. That wait
    // took far longer than reading the GPS. A power cut can only lose the
    // newest entries.
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.execute_batch(
        "PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS clips (
             path TEXT PRIMARY KEY,
             size INTEGER NOT NULL,
             modified_ms INTEGER NOT NULL,
             decoder TEXT NOT NULL,
             points BLOB NOT NULL
         ) WITHOUT ROWID;",
    )?;
    Ok(db)
}

fn discard_if_damaged(root: &Path, e: &rusqlite::Error) {
    if matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
    ) {
        for name in ["gps_cache.db", "gps_cache.db-wal", "gps_cache.db-shm"] {
            let _ = std::fs::remove_file(root.join(".tripviewer").join(name));
        }
    }
}

// Points as fixed-size little-endian records after one tag byte. JSON would be
// about four times the size.
const PLAIN: u8 = 0;
const TIMED: u8 = 1;
const POINT_LEN: usize = 6 * 8 + 1;

fn encode(points: &Decoded) -> Vec<u8> {
    fn point(out: &mut Vec<u8>, p: &GpsPoint) {
        for v in [p.t_offset_s, p.lat, p.lon, p.speed_mps, p.heading_deg, p.altitude_m] {
            out.extend(v.to_le_bytes());
        }
        out.push(p.fix_ok as u8);
    }
    match points {
        Decoded::Other(points) => {
            let mut out = vec![PLAIN];
            points.iter().for_each(|p| point(&mut out, p));
            out
        }
        Decoded::Viofo(points) => {
            let mut out = vec![TIMED];
            for p in points {
                point(&mut out, &p.point);
                out.extend(p.utc.and_utc().timestamp_millis().to_le_bytes());
            }
            out
        }
    }
}

fn decode(bytes: &[u8]) -> Option<Decoded> {
    fn point(b: &[u8]) -> GpsPoint {
        let v = |i: usize| f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        GpsPoint {
            t_offset_s: v(0),
            lat: v(1),
            lon: v(2),
            speed_mps: v(3),
            heading_deg: v(4),
            altitude_m: v(5),
            fix_ok: b[48] != 0,
        }
    }
    let (&tag, rest) = bytes.split_first()?;
    let record = match tag {
        PLAIN => POINT_LEN,
        TIMED => POINT_LEN + 8,
        _ => return None,
    };
    if rest.len() % record != 0 {
        return None;
    }
    let records = rest.chunks_exact(record);
    if tag == PLAIN {
        return Some(Decoded::Other(records.map(point).collect()));
    }
    records
        .map(|b| {
            let ms = i64::from_le_bytes(b[POINT_LEN..].try_into().ok()?);
            Some(TimedGpsPoint {
                utc: DateTime::from_timestamp_millis(ms)?.naive_utc(),
                point: point(b),
            })
        })
        .collect::<Option<_>>()
        .map(Decoded::Viofo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    // The open connection is shared, so tests that use it take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn point(t: f64) -> GpsPoint {
        GpsPoint {
            t_offset_s: t,
            lat: 45.123_456_789,
            lon: -10.5,
            speed_mps: 12.3,
            heading_deg: 87.4,
            altitude_m: 245.1,
            fix_ok: true,
        }
    }

    fn archive() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".tripviewer")).unwrap();
        fs::write(root.path().join(".tripviewer/tripviewer.db"), b"").unwrap();
        fs::create_dir_all(root.path().join("Videos")).unwrap();
        let clip = root.path().join("Videos/a.MP4");
        fs::write(&clip, b"one").unwrap();
        (root, clip)
    }

    fn cached(clip: &Path, kind: CameraKind) -> Option<usize> {
        match get(&key(clip, kind)?)? {
            Decoded::Other(p) => Some(p.len()),
            Decoded::Viofo(p) => Some(p.len()),
        }
    }

    #[test]
    fn points_survive_exactly() {
        let points = vec![point(0.1), point(1.0 / 3.0)];
        let Some(Decoded::Other(back)) = decode(&encode(&Decoded::Other(points.clone()))) else {
            panic!("plain points");
        };
        assert_eq!(back, points);

        let utc = DateTime::from_timestamp_millis(1_797_553_378_250).unwrap().naive_utc();
        let timed = vec![TimedGpsPoint { utc, point: point(2.5) }];
        let Some(Decoded::Viofo(back)) = decode(&encode(&Decoded::Viofo(timed))) else {
            panic!("timed points");
        };
        assert_eq!((back[0].utc, &back[0].point), (utc, &point(2.5)));
        assert!(decode(&[PLAIN, 1, 2]).is_none());
        assert!(decode(&[]).is_none());
    }

    #[test]
    fn an_entry_ends_when_the_clip_or_camera_changes() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let (root, clip) = archive();
        assert_eq!(cached(&clip, CameraKind::WolfBox), None);
        put(&key(&clip, CameraKind::WolfBox).unwrap(), &Decoded::Other(vec![point(0.0)]));
        assert_eq!(cached(&clip, CameraKind::WolfBox), Some(1));
        assert_eq!(cached(&clip, CameraKind::Mai70), None);
        // "No GPS" is an answer too, unlike a missing entry.
        put(&key(&clip, CameraKind::Mai70).unwrap(), &Decoded::Other(vec![]));
        assert_eq!(cached(&clip, CameraKind::Mai70), Some(0));

        fs::write(&clip, b"longer").unwrap();
        assert_eq!(cached(&clip, CameraKind::Mai70), None);

        put(&key(&clip, CameraKind::Mai70).unwrap(), &Decoded::Other(vec![]));
        prune(root.path(), [clip.to_str().unwrap()].into_iter());
        assert_eq!(cached(&clip, CameraKind::Mai70), Some(0));
        prune(root.path(), std::iter::empty());
        assert_eq!(cached(&clip, CameraKind::Mai70), None);
        close();
    }

    #[test]
    fn a_damaged_cache_is_replaced_and_clips_outside_an_archive_are_not_cached() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        close();
        let (root, clip) = archive();
        fs::write(db_file(root.path()), vec![b'x'; 5000]).unwrap();
        put(&key(&clip, CameraKind::WolfBox).unwrap(), &Decoded::Other(vec![point(0.0)]));
        assert_eq!(cached(&clip, CameraKind::WolfBox), Some(1));
        close();

        let other = tempfile::tempdir().unwrap();
        let clip = other.path().join("a.MP4");
        fs::write(&clip, b"one").unwrap();
        assert!(key(&clip, CameraKind::WolfBox).is_none());
    }
}
