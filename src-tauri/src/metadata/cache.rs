//! Reuse successful scan probes in a disposable archive-local database.
//! Missing files, unreadable cache entries and failed writes fall back to probing.

use super::mp4_probe;
use crate::{error::AppError, model::ChannelMeta, paths};
use rusqlite::{params, Connection, ErrorCode};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const APPLICATION_ID: i32 = 0x5456_4d43;
const SCHEMA_VERSION: i32 = 1;
// Bump when metadata parsing changes.
const PROBE_VERSION: i32 = 1;
const FILE_NAME: &str = "metadata_cache.db";

type Entry = (String, ChannelMeta);

pub(crate) struct MetadataCache {
    root: PathBuf,
    saved: HashMap<String, Entry>,
    pending: Mutex<HashMap<String, Entry>>,
}

fn fingerprint(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let nanos =
        |time: std::time::SystemTime| time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_nanos());
    let modified = nanos(meta.modified().ok()?)?;
    let created = meta.created().ok().and_then(nanos);
    let stamp = format!("{}:{modified}:{created:?}", meta.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // A replacement or rewrite can keep the original size and mtime.
        // Leave out the device and inode numbers: they can change each time a
        // drive is connected (Linux makes up new inodes for exFAT and FAT), and
        // the cache matters most on external drives.
        Some(format!("{stamp}:{}:{}", meta.ctime(), meta.ctime_nsec()))
    }
    #[cfg(not(unix))]
    Some(stamp)
}

fn open_db(root: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(root.join(".tripviewer").join(FILE_NAME))?;
    let app_id: i32 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if app_id == APPLICATION_ID && version == SCHEMA_VERSION {
        return Ok(db);
    }
    // Initialize only an empty DB. Leave an incompatible file alone so we
    // can't alter anything that belongs to another process or application.
    let tx = db.unchecked_transaction()?;
    let objects: i64 = tx.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |r| r.get(0))?;
    if app_id != 0 || version != 0 || objects != 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute_batch(
        "CREATE TABLE files (
            path TEXT PRIMARY KEY,
            stamp TEXT NOT NULL,
            probe_version INTEGER NOT NULL,
            payload TEXT NOT NULL
         ) WITHOUT ROWID;",
    )?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(db)
}

fn discard_if_damaged(root: &Path, e: &rusqlite::Error) {
    if matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
    ) {
        for name in [FILE_NAME, "metadata_cache.db-journal"] {
            let _ = fs::remove_file(root.join(".tripviewer").join(name));
        }
    }
}

impl MetadataCache {
    pub(crate) fn load(root: &Path) -> Option<Self> {
        Self::read(root)
            .or_else(|e| {
                discard_if_damaged(root, &e);
                Self::read(root)
            })
            .map_err(|e| eprintln!("[metadata] cache unavailable: {e}"))
            .ok()
    }

    fn read(root: &Path) -> rusqlite::Result<Self> {
        let db = open_db(root)?;
        let mut stmt =
            db.prepare("SELECT path, stamp, payload FROM files WHERE probe_version = ?1")?;
        let rows = stmt.query_map([PROBE_VERSION], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut saved = HashMap::new();
        for (path, stamp, json) in rows.flatten() {
            if let Ok(meta) = serde_json::from_str::<ChannelMeta>(&json) {
                if meta.duration_s.is_finite() && meta.duration_s >= 0.0 && meta.fps_den > 0 {
                    saved.insert(path, (stamp, meta));
                }
            }
        }
        Ok(Self {
            root: root.to_path_buf(),
            saved,
            pending: Mutex::default(),
        })
    }

    pub(crate) fn probe(&self, path: &Path) -> Result<ChannelMeta, AppError> {
        self.probe_with(path, || mp4_probe::probe(path))
    }

    fn probe_with(
        &self,
        path: &Path,
        probe: impl FnOnce() -> Result<ChannelMeta, AppError>,
    ) -> Result<ChannelMeta, AppError> {
        let Ok(key) = paths::to_archive_relative(path, &self.root) else {
            return probe();
        };
        let Some(stamp) = fingerprint(path) else {
            return probe();
        };
        if let Some((saved, meta)) = self.saved.get(&key) {
            if saved == &stamp {
                return Ok(meta.clone());
            }
        }
        if let Ok(pending) = self.pending.lock() {
            if let Some((saved, meta)) = pending.get(&key) {
                if saved == &stamp {
                    return Ok(meta.clone());
                }
            }
        }
        let meta = probe()?;
        // Never publish a probe taken across a source change.
        if fingerprint(path).as_ref() == Some(&stamp) {
            if let Ok(mut pending) = self.pending.lock() {
                pending.insert(key, (stamp, meta.clone()));
            }
        }
        Ok(meta)
    }

    pub(crate) fn finish(self, full_scan: bool) {
        if let Err(e) = self.write(full_scan) {
            eprintln!("[metadata] cache not saved: {e}");
        }
    }

    fn write(self, full_scan: bool) -> rusqlite::Result<()> {
        let pending = self.pending.into_inner().unwrap_or_default();
        let missing: Vec<_> = if full_scan {
            self.saved
                .keys()
                .filter(|key| self.root.join(key).try_exists().is_ok_and(|exists| !exists))
                .collect()
        } else {
            Vec::new()
        };
        if pending.is_empty() && missing.is_empty() {
            return Ok(());
        }
        let db = open_db(&self.root)?;
        let tx = db.unchecked_transaction()?;
        for key in missing {
            // Avoid removing a row refreshed by another scan.
            tx.execute(
                "DELETE FROM files WHERE path = ?1 AND stamp = ?2",
                params![key, self.saved[key].0],
            )?;
        }
        for (path, (stamp, meta)) in pending {
            let Ok(payload) = serde_json::to_string(&meta) else {
                continue;
            };
            tx.execute(
                "INSERT OR REPLACE INTO files (path, stamp, probe_version, payload)
                 VALUES (?1, ?2, ?3, ?4)",
                params![path, stamp, PROBE_VERSION, payload],
            )?;
        }
        tx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::FileTimes, time::Duration};

    const CLIP: &str = "clip.mp4";

    fn archive() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".tripviewer")).unwrap();
        fs::write(root.path().join(CLIP), b"synthetic").unwrap();
        root
    }

    fn meta() -> ChannelMeta {
        ChannelMeta {
            duration_s: 3.0,
            width: 64,
            height: 64,
            fps_num: 30,
            fps_den: 1,
            codec: "h264".into(),
            has_gpmd_track: false,
        }
    }

    fn populate(root: &Path) {
        let cache = MetadataCache::load(root).unwrap();
        let path = root.join(CLIP);
        cache.probe_with(&path, || Ok(meta())).unwrap();
        cache
            .probe_with(&path, || panic!("duplicate scan probe"))
            .unwrap();
        cache.write(false).unwrap();
    }

    #[test]
    fn unchanged_metadata_survives_reopen_in_its_own_archive() {
        let root = archive();
        populate(root.path());
        let cache = MetadataCache::load(root.path()).unwrap();
        let reused = cache
            .probe_with(&root.path().join(CLIP), || panic!("cache miss"))
            .unwrap();
        assert_eq!(reused.duration_s, 3.0);
        let other = archive();
        let cache = MetadataCache::load(other.path()).unwrap();
        assert!(cache
            .probe_with(&other.path().join(CLIP), || Err(AppError::NotVideo(
                "fresh".into()
            )))
            .is_err());
    }

    #[test]
    fn replacement_changed_and_missing_files_are_cache_misses() {
        let root = archive();
        populate(root.path());
        let path = root.path().join(CLIP);
        let cache = MetadataCache::load(root.path()).unwrap();
        let expect_miss = || cache.probe_with(&path, || Err(AppError::NotVideo("fresh".into())));
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(123)))
            .unwrap();
        assert!(expect_miss().is_err());
        fs::write(&path, b"changed size").unwrap();
        assert!(expect_miss().is_err());
        fs::remove_file(&path).unwrap();
        assert!(expect_miss().is_err());
        cache.write(true).unwrap();
        assert!(MetadataCache::load(root.path()).unwrap().saved.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn same_size_replacement_with_preserved_mtime_is_a_miss() {
        use std::os::unix::fs::MetadataExt;
        let root = archive();
        let path = root.path().join(CLIP);
        let original = fs::metadata(&path).unwrap().modified().unwrap();
        populate(root.path());
        let changed = |path: &Path| {
            let meta = fs::metadata(path).unwrap();
            (meta.ctime(), meta.ctime_nsec())
        };
        let before = changed(&path);
        let replacement = root.path().join("replacement.mp4");
        // Files written within one tick of the kernel's clock get the same
        // change time, so replace it again until the clock has moved on.
        for _ in 0..200 {
            fs::write(&replacement, b"different").unwrap();
            fs::File::options()
                .write(true)
                .open(&replacement)
                .unwrap()
                .set_times(FileTimes::new().set_modified(original))
                .unwrap();
            fs::rename(&replacement, &path).unwrap();
            if changed(&path) != before {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_ne!(changed(&path), before, "the change time never moved");
        assert!(MetadataCache::load(root.path())
            .unwrap()
            .probe_with(&path, || Err(AppError::NotVideo("fresh".into())))
            .is_err());
    }

    #[test]
    fn failed_changed_and_unfinished_probes_are_not_saved() {
        let root = archive();
        let path = root.path().join(CLIP);
        let cache = MetadataCache::load(root.path()).unwrap();
        assert!(cache
            .probe_with(&path, || Err(AppError::NotVideo("bad".into())))
            .is_err());
        cache
            .probe_with(&path, || {
                fs::write(&path, b"changed while reading").unwrap();
                Ok(meta())
            })
            .unwrap();
        cache.write(false).unwrap();
        let cache = MetadataCache::load(root.path()).unwrap();
        assert!(cache.saved.is_empty());
        cache.probe_with(&path, || Ok(meta())).unwrap();
        drop(cache);
        assert!(MetadataCache::load(root.path()).unwrap().saved.is_empty());
    }

    #[test]
    fn stale_corrupt_and_incompatible_cache_is_disposable() {
        let root = archive();
        let path = root.path().join(".tripviewer").join(FILE_NAME);
        fs::write(root.path().join(".tripviewer/tripviewer.db"), b"keep").unwrap();
        populate(root.path());
        let conn = open_db(root.path()).unwrap();
        conn.execute("UPDATE files SET probe_version = -1", [])
            .unwrap();
        assert!(MetadataCache::load(root.path()).unwrap().saved.is_empty());
        conn.execute(
            "UPDATE files SET probe_version = ?1, payload = 'bad'",
            [PROBE_VERSION],
        )
        .unwrap();
        assert!(MetadataCache::load(root.path()).unwrap().saved.is_empty());
        conn.pragma_update(None, "user_version", -1_i32).unwrap();
        assert!(MetadataCache::load(root.path()).is_none());
        drop(conn);
        fs::write(&path, vec![b'x'; 5000]).unwrap();
        assert!(MetadataCache::load(root.path()).unwrap().saved.is_empty());
        populate(root.path());
        assert_eq!(
            fs::read(root.path().join(".tripviewer/tripviewer.db")).unwrap(),
            b"keep"
        );
        assert!(MetadataCache::load(root.path())
            .unwrap()
            .saved
            .contains_key(CLIP));
    }

    #[cfg(unix)]
    #[test]
    fn an_archive_behind_a_symlink_is_cached() {
        let root = archive();
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("archive");
        std::os::unix::fs::symlink(root.path(), &link).unwrap();
        populate(&link);
        assert_eq!(MetadataCache::load(&link).unwrap().saved.len(), 1);
    }

    #[test]
    fn overlapping_scans_do_not_replace_each_others_snapshot() {
        let root = archive();
        let second = root.path().join("second.mp4");
        fs::write(&second, b"second").unwrap();
        let left = MetadataCache::load(root.path()).unwrap();
        let right = MetadataCache::load(root.path()).unwrap();
        std::thread::scope(|scope| {
            let path = root.path().join(CLIP);
            scope.spawn(move || {
                left.probe_with(&path, || Ok(meta())).unwrap();
                left.write(false).unwrap();
            });
            scope.spawn(move || {
                right.probe_with(&second, || Ok(meta())).unwrap();
                right.write(false).unwrap();
            });
        });
        assert_eq!(MetadataCache::load(root.path()).unwrap().saved.len(), 2);
    }
}
