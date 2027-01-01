//! Per-archive DB migration: relocate the legacy single-archive DB at
//! `app_data_dir/tripviewer.db` into `<archive_root>/.tripviewer/tripviewer.db`
//! so the user's metadata travels with their video drive.
//!
//! Triggered on launch when:
//! - the legacy file at `app_data_dir/tripviewer.db` exists, AND
//! - `AppSettings.last_archive` is `None`, AND
//! - we can derive an archive root from the legacy DB's segments.
//!
//! Approach: rename the file in place after a WAL checkpoint. No path
//! rewriting yet — the absolute paths inside the DB stay valid because
//! the user is migrating on the same machine. Cross-OS portability is
//! a separate change that wires the `paths::to/from_archive_relative`
//! helpers into every read/write site.
//!
//! UX-wise this is **silent** when discovery succeeds: the legacy DB
//! has segments whose master_path lives under a `Videos/` folder, so
//! we know the user's archive root without asking. PR 3 will add an
//! explicit "Open archive…" picker so users in the edge case (no
//! segments, or non-standard layout) can pick a folder themselves.
//! Showing a dialog here is not an option — Tauri's blocking dialog
//! API requires the event loop, which the `setup()` callback runs
//! before.
//!
//! The migration is idempotent: if it can't run (no legacy DB, or
//! discovery fails), the legacy file stays where it is and we re-check
//! every launch.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use uuid::Uuid;

use crate::app_settings::AppSettingsHandle;
use crate::db::DbHandle;
use crate::error::AppError;
use crate::model::{derive_segment_id, derive_trip_id};
use crate::paths;
use crate::timelapse::worker::{discover_library_root, DiscoveredRoot};

/// Outcome of a migration attempt. The string is logged to stderr for
/// post-launch debugging; the frontend doesn't see this directly.
pub enum MigrationOutcome {
    NotNeeded,
    Migrated { archive_root: PathBuf },
    Skipped { reason: String },
}

/// Run the per-archive migration if the launch state warrants it.
pub fn run_if_needed(
    app_data_dir: &Path,
    settings: &AppSettingsHandle,
) -> Result<MigrationOutcome, AppError> {
    let legacy_db_path = app_data_dir.join("tripviewer.db");
    if !legacy_db_path.exists() {
        return Ok(MigrationOutcome::NotNeeded);
    }
    if settings.read().last_archive.is_some() {
        return Ok(MigrationOutcome::NotNeeded);
    }

    // Pull any unmigrated per-machine settings out of the legacy DB
    // before we move it. Idempotent (gated by schema_version inside
    // app_settings) — for users who already went through the JSON
    // settings migration this is a no-op.
    {
        let conn = Connection::open(&legacy_db_path)?;
        if let Err(e) = crate::app_settings::migrate_from_sqlite(settings, &conn) {
            eprintln!("[migration_v2] settings extraction failed: {e}");
        }
    }

    // Derive the archive root from the legacy DB's segments. Only the
    // `Library` variant (parent-of-Videos) is treated as confident
    // enough to auto-migrate: that's the structured layout the import
    // pipeline produces. `SegmentParent` (no Videos/ ancestor) means
    // the user scanned in place from an arbitrary folder; auto-moving
    // their DB into a hidden subfolder there would be surprising, so
    // we leave it alone until they open that folder themselves (see
    // `adopt_legacy_db`).
    let archive_root: PathBuf = {
        let conn = Connection::open(&legacy_db_path)?;
        match discover_library_root(&conn) {
            Ok(DiscoveredRoot::Library(p)) => p,
            Ok(DiscoveredRoot::SegmentParent(p)) => {
                return Ok(MigrationOutcome::Skipped {
                    reason: format!(
                        "segments live under {} but no Videos/ ancestor — \
                         auto-migration only handles structured archives. \
                         It moves when the user opens that folder.",
                        p.display()
                    ),
                });
            }
            Err(e) => {
                return Ok(MigrationOutcome::Skipped {
                    reason: format!("could not derive archive root from segments: {e}"),
                });
            }
        }
    };

    // Pre-flight: refuse if the chosen folder already has a per-archive
    // DB. Better safe than overwriting.
    let new_db_path = archive_root.join(".tripviewer").join("tripviewer.db");
    if new_db_path.exists() {
        return Ok(MigrationOutcome::Skipped {
            reason: format!(
                "target archive already has a Trip Viewer DB at {}: \
                 refusing to overwrite",
                new_db_path.display()
            ),
        });
    }

    move_legacy_db(app_data_dir, &archive_root)?;

    settings.update(|s| {
        s.last_archive = Some(archive_root.to_string_lossy().into_owned());
    })?;

    Ok(MigrationOutcome::Migrated { archive_root })
}

/// Called when the user opens `archive_root` by hand. If the legacy DB is
/// still in `app_data_dir` and describes this folder, move it in, so the
/// archive opens with its tags, places and timelapses instead of a new
/// empty DB. Returns whether it was moved.
///
/// `run_if_needed` leaves the legacy DB behind when the videos aren't
/// under a `Videos/` folder, or when the drive was offline at launch.
///
/// Only an exact match counts: timelapses are looked up in
/// `<archive_root>/Timelapses`, so moving the DB to a parent folder would
/// break those links.
///
/// Callers must not open the archive if this fails. That would create an
/// empty DB there, and the legacy one could then never be moved in.
pub fn adopt_legacy_db(app_data_dir: &Path, archive_root: &Path) -> Result<bool, AppError> {
    let legacy_db_path = app_data_dir.join("tripviewer.db");
    if !legacy_db_path.exists() || archive_root.join(".tripviewer/tripviewer.db").exists() {
        return Ok(false);
    }
    let legacy_root = {
        let conn = Connection::open(&legacy_db_path)?;
        match discover_library_root(&conn) {
            Ok(DiscoveredRoot::Library(p) | DiscoveredRoot::SegmentParent(p)) => p,
            // No segments, so nothing ties it to this or any folder.
            Err(_) => return Ok(false),
        }
    };
    // Compare canonical paths: the user may reach the folder through a
    // symlink or, on Windows, with different letter case.
    let same = match (dunce::canonicalize(&legacy_root), dunce::canonicalize(archive_root)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same {
        return Ok(false);
    }
    move_legacy_db(app_data_dir, archive_root)?;
    Ok(true)
}

/// The 0.3.x DB as it was before the update, kept in `app_data_dir`.
const LEGACY_BACKUP: &str = "tripviewer-before-0.4.db";

/// Copy the legacy DB to `<archive_root>/.tripviewer/`, verify the copy,
/// then set the original aside as [`LEGACY_BACKUP`]. The caller has checked there's no DB there.
fn move_legacy_db(app_data_dir: &Path, archive_root: &Path) -> Result<(), AppError> {
    let legacy_db_path = app_data_dir.join("tripviewer.db");
    let new_db_dir = archive_root.join(".tripviewer");
    let new_db_path = new_db_dir.join("tripviewer.db");

    // Checkpoint the WAL into the main file so the rename is safe to
    // do on the .db alone. Without this, an outstanding WAL would
    // either be orphaned at the legacy location (lost) or copied to
    // the new location (race-prone).
    {
        let conn = Connection::open(&legacy_db_path)?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    }

    std::fs::create_dir_all(&new_db_dir)?;

    // Copy first, verify, then delete the source. `fs::rename` only
    // works within a single filesystem; the typical migration moves
    // from the OS drive (~/.local/share) onto the user's NTFS/ext4
    // archive volume, which is a different mount, and would fail with
    // EXDEV. Copy is also a safer pattern for irreplaceable data —
    // a torn copy can be retried, but a half-moved rename can't.
    let src_segments: i64 = {
        let conn = Connection::open(&legacy_db_path)?;
        conn.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0))?
    };

    if let Err(e) = std::fs::copy(&legacy_db_path, &new_db_path) {
        // A partial file here would look like an existing archive DB and
        // block every later attempt.
        let _ = std::fs::remove_file(&new_db_path);
        return Err(e.into());
    }

    // Sanity-check the destination before unlinking the source. If
    // anything's off (truncated copy, schema corruption, segment count
    // mismatch), roll back the destination and leave the legacy file
    // for retry next launch.
    let dest_segments: i64 = match Connection::open(&new_db_path) {
        Ok(conn) => match conn.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0)) {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_file(&new_db_path);
                return Err(AppError::Internal(format!(
                    "destination DB unreadable after copy, rolled back: {e}"
                )));
            }
        },
        Err(e) => {
            let _ = std::fs::remove_file(&new_db_path);
            return Err(AppError::Internal(format!(
                "destination DB unopenable after copy, rolled back: {e}"
            )));
        }
    };
    if dest_segments != src_segments {
        let _ = std::fs::remove_file(&new_db_path);
        return Err(AppError::Internal(format!(
            "segment count mismatch after copy: src={src_segments}, dest={dest_segments}"
        )));
    }

    // Self-check passed. Set the legacy file aside under a name nothing
    // reads, rather than deleting it: tags can't be recreated, so if a later
    // step of the update goes wrong this is the only way to get them back.
    std::fs::rename(&legacy_db_path, app_data_dir.join(LEGACY_BACKUP))?;

    // Sweep stale WAL/SHM files left at the legacy location. After
    // wal_checkpoint(TRUNCATE) and the source delete these have no
    // purpose; SQLite will recreate fresh ones at the new location.
    for ext in ["-wal", "-shm"] {
        let stale = app_data_dir.join(format!("tripviewer.db{ext}"));
        if stale.exists() {
            let _ = std::fs::remove_file(stale);
        }
    }

    Ok(())
}

/// Rewrite `segments.master_path` to archive-relative form *and*
/// recompute every segment / trip UUID off the new path so the IDs
/// are stable when the same archive is opened on a different OS.
///
/// Cascades through every FK column so tag and timelapse-job links
/// survive: `tags.segment_id`, `tags.trip_id`, `scan_runs.segment_id`,
/// `segments.trip_id`, `timelapse_jobs.trip_id`, `trip_gps.trip_id`,
/// `manual_trip_merges.{primary,absorbed}_trip_id`.
///
/// Idempotent at the call site: gated by
/// `AppSettings.cross_os_migrated_archives` so it runs at most once
/// per archive root. Within the function we still skip rows that
/// don't need rewriting (path already relative, or path lives outside
/// the archive root).
pub fn rebuild_for_cross_os(
    db: &DbHandle,
    settings: &AppSettingsHandle,
) -> Result<RebuildOutcome, AppError> {
    let archive_root = db.archive_root().to_path_buf();
    let archive_str = archive_root.to_string_lossy().into_owned();

    if settings
        .read()
        .cross_os_migrated_archives
        .iter()
        .any(|p| p == &archive_str)
    {
        return Ok(RebuildOutcome::AlreadyDone);
    }

    let segments_remapped = rebuild_in_transaction(db, &archive_str)?;

    settings.update(|s| {
        if !s.cross_os_migrated_archives.iter().any(|p| p == &archive_str) {
            s.cross_os_migrated_archives.push(archive_str.clone());
        }
    })?;

    Ok(RebuildOutcome::Migrated { segments_remapped })
}

/// Whether stored paths and ids are known to match what a scan produces.
///
/// Until they are, a scan must not save: it deletes rows for clips it didn't
/// see, and every clip looks unseen if its row still has the old id.
pub fn is_rebuilt(settings: &AppSettingsHandle, archive_root: &Path) -> bool {
    let root = archive_root.to_string_lossy();
    settings.read().cross_os_migrated_archives.iter().any(|p| *p == root)
}

pub enum RebuildOutcome {
    AlreadyDone,
    Migrated { segments_remapped: usize },
}

/// Relativizes stored paths that may reach the archive root by another name.
///
/// 0.3.x stored paths the way the user reached the folder, while the root
/// here is resolved. They differ for a symlink, a Windows drive letter mapped
/// to a network share, or `/home` on distros where it links to `/var/home`.
struct RootAliases {
    root: PathBuf,
    /// Names for the root seen so far, starting with the resolved one.
    known: Vec<String>,
    /// Folders already checked and found to be outside the archive, so a
    /// library with many such rows doesn't hit the disk for each one.
    outside: HashSet<PathBuf>,
}

impl RootAliases {
    fn new(archive_str: &str) -> Self {
        Self {
            root: PathBuf::from(archive_str),
            known: vec![archive_str.to_string()],
            outside: HashSet::new(),
        }
    }

    fn relativize(&mut self, stored: &str) -> Option<String> {
        if let Some(rel) = self.known.iter().find_map(|k| paths::relativize_str(stored, k)) {
            return Some(rel);
        }
        let path = Path::new(stored);
        let parent = path.parent().filter(|_| path.is_absolute())?;
        if self.outside.contains(parent) {
            return None;
        }
        // Look for the ancestor that *is* the root, rather than resolving the
        // file itself: the file may be gone, and a link inside the archive
        // must stay in the path because that's how the scanner sees it.
        let alias = parent
            .ancestors()
            .find(|a| dunce::canonicalize(a).is_ok_and(|c| c == self.root));
        let Some(alias) = alias else {
            self.outside.insert(parent.to_path_buf());
            return None;
        };
        let alias = alias.to_string_lossy().into_owned();
        let rel = paths::relativize_str(stored, &alias);
        self.known.push(alias);
        rel
    }
}

/// Finds the new id of a clip whose old id doesn't come from its front file.
///
/// A clip's id comes from the file of the camera that started first, but
/// `master_path` names the front camera's. So this works out the id that each
/// file in the library would have had.
struct ClipIds<'a> {
    root: &'a Path,
    /// New ids by old ones, for each way the library's folder was written.
    by_folder: HashMap<String, HashMap<String, String>>,
}

impl ClipIds<'_> {
    /// `stored` is the absolute path in the row, and `rel` the same one from
    /// the library's folder.
    fn new_id(&mut self, old_id: &str, stored: &str, rel: &str) -> Option<String> {
        let (folder, end) = stored.split_at_checked(stored.len().checked_sub(rel.len())?)?;
        let root = self.root;
        let ids = self.by_folder.entry(folder.to_string()).or_insert_with(|| {
            let backslash = end.contains('\\') || folder.ends_with('\\');
            crate::scan::walker::find_video_files(root)
                .iter()
                .filter_map(|file| {
                    let start = crate::scan::naming::parse_path(file).ok()?.start_time;
                    let rel = paths::to_archive_relative(file, root).ok()?;
                    let end = if backslash { rel.replace('/', "\\") } else { rel.clone() };
                    let old = derive_segment_id(&format!("{folder}{end}"), start);
                    Some((old.to_string(), derive_segment_id(&rel, start).to_string()))
                })
                .collect()
        });
        ids.get(old_id).cloned()
    }
}

/// The id of the trip that starts with this clip.
fn trip_of(clip_id: &str) -> Option<String> {
    Some(derive_trip_id(Uuid::parse_str(clip_id).ok()?).to_string())
}

fn rebuild_in_transaction(db: &DbHandle, archive_str: &str) -> Result<usize, AppError> {
    // Snapshot rows we may need to remap. Done with a short-lived lock
    // so we can release before re-locking for the transaction; SQLite
    // doesn't support nested transactions and `db.lock()` returns the
    // single shared connection.
    struct SegRow {
        id: String,
        master_path: String,
        start_ms: i64,
    }
    let (segs, first_clips, merges) = {
        let conn = db
            .lock()
            .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
        let segs: Vec<SegRow> = {
            let mut stmt = conn.prepare(
                "SELECT id, master_path, start_time_ms FROM segments
                 WHERE is_tombstone = 0 AND master_path != ''",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(SegRow {
                    id: r.get(0)?,
                    master_path: r.get(1)?,
                    start_ms: r.get(2)?,
                })
            })?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r?);
            }
            v
        };
        // Each trip's first clip that is left.
        let first_clips: Vec<(String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT t.id, (SELECT s.id FROM segments s WHERE s.trip_id = t.id
                               ORDER BY s.start_time_ms LIMIT 1) AS clip
                 FROM trips t WHERE clip IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        (segs, first_clips, crate::db::manual_trip_merges::list_merges(&conn)?)
    };

    let mut seg_id_remap: HashMap<String, String> = HashMap::new();
    let mut seg_path_remap: HashMap<String, String> = HashMap::new();
    let mut aliases = RootAliases::new(archive_str);
    let mut clip_ids = ClipIds { root: Path::new(archive_str), by_folder: HashMap::new() };

    for s in &segs {
        let Some(rel) = aliases.relativize(&s.master_path) else {
            // Path doesn't live under archive_root — leave the row
            // alone. Its UUID stays absolute-derived, which is OS-
            // specific but at least internally consistent. PR 3's
            // archive switcher gives users a way to relocate these.
            continue;
        };
        let already_relative = !Path::new(&s.master_path).is_absolute();
        if already_relative && rel == s.master_path {
            // Nothing to do — already in storage form.
            continue;
        }
        let start_time = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(s.start_ms)
            .ok_or_else(|| AppError::Internal(format!("invalid start_time_ms {}", s.start_ms)))?
            .naive_utc();
        let mut new_id = derive_segment_id(&rel, start_time).to_string();
        if derive_segment_id(&s.master_path, start_time).to_string() != s.id {
            if let Some(id) = clip_ids.new_id(&s.id, &s.master_path, &rel) {
                new_id = id;
            }
        }
        if new_id == s.id {
            // UUID happens to land on the same value (path unchanged).
            // Skip cascade work for this row.
            continue;
        }
        seg_id_remap.insert(s.id.clone(), new_id);
        seg_path_remap.insert(s.id.clone(), rel);
    }

    // From every clip and not only from the trips, because a trip that was
    // merged into another only lives on in `manual_trip_merges`.
    let mut trip_id_remap: HashMap<String, String> = seg_id_remap
        .iter()
        .filter_map(|(old, new)| Some((trip_of(old)?, trip_of(new)?)))
        .collect();
    // If the clip that gave a trip its id is gone, the trip gets the id of the
    // first one left, as a scan would do. Not if that one starts a trip that
    // was merged into this one, because then the merge keeps them together.
    for (trip, clip) in &first_clips {
        let merged = trip_of(clip).is_some_and(|own| merges.contains_key(&own));
        if trip_id_remap.contains_key(trip) || merged {
            continue;
        }
        if let Some(new) = seg_id_remap.get(clip).and_then(|new| trip_of(new)) {
            trip_id_remap.insert(trip.clone(), new);
        }
    }

    if seg_id_remap.is_empty() {
        return Ok(0);
    }

    let mut conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    let tx = conn.transaction()?;
    // `trip_gps.trip_id` is a real foreign key, and startup may already have
    // saved tracks under the old ids. Child and parent can't change in one
    // statement, so check the key at commit. Resets itself after the commit.
    tx.pragma_update(None, "defer_foreign_keys", "ON")?;

    // Cascade references first (while old IDs still resolve in
    // segments/trips). Only `trip_gps` has a constraint; for the rest the
    // ordering is for code-level consistency rather than DB safety.
    for (old_id, new_id) in &seg_id_remap {
        tx.execute(
            "UPDATE tags SET segment_id = ?1 WHERE segment_id = ?2",
            params![new_id, old_id],
        )?;
        tx.execute(
            "UPDATE scan_runs SET segment_id = ?1 WHERE segment_id = ?2",
            params![new_id, old_id],
        )?;
    }
    for (old_id, new_id) in &trip_id_remap {
        tx.execute(
            "UPDATE tags SET trip_id = ?1 WHERE trip_id = ?2",
            params![new_id, old_id],
        )?;
        tx.execute(
            "UPDATE trip_gps SET trip_id = ?1 WHERE trip_id = ?2",
            params![new_id, old_id],
        )?;
        tx.execute(
            "UPDATE timelapse_jobs SET trip_id = ?1 WHERE trip_id = ?2",
            params![new_id, old_id],
        )?;
        tx.execute(
            "UPDATE manual_trip_merges SET primary_trip_id = ?1 WHERE primary_trip_id = ?2",
            params![new_id, old_id],
        )?;
        tx.execute(
            "UPDATE manual_trip_merges SET absorbed_trip_id = ?1 WHERE absorbed_trip_id = ?2",
            params![new_id, old_id],
        )?;
        tx.execute(
            "UPDATE segments SET trip_id = ?1 WHERE trip_id = ?2",
            params![new_id, old_id],
        )?;
    }

    // Now update the canonical rows. SQLite allows updating a PK
    // directly as long as no UNIQUE conflict exists; UUID collisions
    // between old and new are astronomically unlikely.
    for (old_id, new_id) in &seg_id_remap {
        let new_path = seg_path_remap
            .get(old_id)
            .expect("seg_id_remap and seg_path_remap built together");
        tx.execute(
            "UPDATE segments SET id = ?1, master_path = ?2 WHERE id = ?3",
            params![new_id, new_path, old_id],
        )?;
    }
    for (old_id, new_id) in &trip_id_remap {
        tx.execute(
            "UPDATE trips SET id = ?1 WHERE id = ?2",
            params![new_id, old_id],
        )?;
    }

    tx.commit()?;
    Ok(seg_id_remap.len())
}

/// One-shot cleanup of orphan files in `app_data_dir` that previous
/// versions of Trip Viewer left behind.
pub fn cleanup_orphan_files(app_data_dir: &Path) {
    // recovery-config.json — referenced nowhere in current Rust or
    // TS code (verified via grep). Delete on sight.
    let orphan = app_data_dir.join("recovery-config.json");
    if orphan.exists() {
        match std::fs::remove_file(&orphan) {
            Ok(()) => eprintln!("[migration_v2] removed orphan {}", orphan.display()),
            Err(e) => eprintln!("[migration_v2] could not remove {}: {e}", orphan.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    const TRIP: &str = "11111111-1111-4111-8111-111111111111";
    const SEG: &str = "22222222-2222-4222-8222-222222222222";

    /// Legacy DB in `<tmp>/appdata` describing one tagged clip in `videos`,
    /// with a finished timelapse and a saved place.
    fn legacy(tmp: &Path, videos: &Path) -> PathBuf {
        let app = tmp.join("appdata");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(videos).unwrap();
        let h = db::open_at_path(&app.join("tripviewer.db"), videos).unwrap();
        let c = h.lock().unwrap();
        c.execute(
            "INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms) VALUES (?1, 1000, 2000, 0)",
            [TRIP],
        )
        .unwrap();
        c.execute(
            "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, last_seen_ms)
             VALUES (?1, ?2, 1000, 1.0, ?3, 0)",
            params![SEG, TRIP, videos.join("clip_F.MP4").to_string_lossy()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO tags (segment_id, name, category, source, created_ms) VALUES (?1, 'keep', 'user', 'user', 0)",
            [SEG],
        )
        .unwrap();
        c.execute(
            "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, output_path, created_at_ms)
             VALUES (?1, '8x', 'F', 'done', 'Timelapses/a.mp4', 0)",
            [TRIP],
        )
        .unwrap();
        c.execute(
            "INSERT INTO places (name, lat, lon, created_ms) VALUES ('Home', 1.0, 2.0, 0)",
            [],
        )
        .unwrap();
        app
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn flat_folder_keeps_its_data_when_opened_by_hand() {
        let tmp = tempfile::tempdir().unwrap();
        let videos = tmp.path().join("My Dashcam");
        let app = legacy(tmp.path(), &videos);
        let settings = AppSettingsHandle::load(&app);

        // Launch leaves a folder without Videos/ alone...
        assert!(matches!(
            run_if_needed(&app, &settings).unwrap(),
            MigrationOutcome::Skipped { .. }
        ));
        assert!(app.join("tripviewer.db").exists());

        // ...and opening it brings the data along, keeping the original.
        assert!(!is_rebuilt(&settings, &dunce::canonicalize(&videos).unwrap()));
        assert!(adopt_legacy_db(&app, &videos).unwrap());
        assert!(!app.join("tripviewer.db").exists());
        let backup = Connection::open(app.join(LEGACY_BACKUP)).unwrap();
        assert_eq!(count(&backup, "SELECT COUNT(*) FROM tags"), 1);

        let h = db::open(&videos).unwrap();
        rebuild_for_cross_os(&h, &settings).unwrap();
        assert!(is_rebuilt(&settings, h.archive_root()));
        let c = h.lock().unwrap();
        assert_eq!(count(&c, "SELECT COUNT(*) FROM segments WHERE master_path = 'clip_F.MP4'"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM tags t JOIN segments s ON s.id = t.segment_id"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM timelapse_jobs j JOIN trips t ON t.id = j.trip_id"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM places"), 1);
    }

    #[test]
    fn library_that_was_offline_at_launch_is_adopted() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let app = legacy(tmp.path(), &lib.join("Videos"));
        assert!(adopt_legacy_db(&app, &lib).unwrap());
        assert!(lib.join(".tripviewer/tripviewer.db").exists());
    }

    #[test]
    fn opening_another_folder_leaves_the_legacy_db_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let videos = tmp.path().join("My Dashcam");
        let app = legacy(tmp.path(), &videos);
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert!(!adopt_legacy_db(&app, &other).unwrap());
        assert!(!adopt_legacy_db(&app, tmp.path()).unwrap());
        assert!(app.join("tripviewer.db").exists());
        assert!(!other.join(".tripviewer").exists());
    }

    #[test]
    fn existing_archive_db_is_never_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let videos = tmp.path().join("My Dashcam");
        let app = legacy(tmp.path(), &videos);
        drop(db::open(&videos).unwrap());
        assert!(!adopt_legacy_db(&app, &videos).unwrap());
        assert!(app.join("tripviewer.db").exists());
        let c = Connection::open(videos.join(".tripviewer/tripviewer.db")).unwrap();
        assert_eq!(count(&c, "SELECT COUNT(*) FROM segments"), 0);
    }

    /// 0.3.x stored paths the way the user reached the folder. Through a
    /// symlink or a mapped network drive that isn't the resolved path
    /// `db::open` uses, and rows left unmatched are deleted by the next scan.
    #[cfg(unix)]
    #[test]
    fn library_reached_through_a_symlink_keeps_its_links() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(real.join("Videos")).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        assert_alias_keeps_links(tmp.path(), &alias);
    }

    /// The same, for the likeliest case on Windows. Needs admin rights for
    /// the `C$` share, so CI runs it by name.
    #[cfg(windows)]
    #[test]
    #[ignore = "maps drive T: to this computer's C$ share"]
    fn library_on_a_mapped_network_drive_keeps_its_links() {
        struct Mapped;
        impl Drop for Mapped {
            fn drop(&mut self) {
                let _ = std::process::Command::new("net").args(["use", "T:", "/delete", "/y"]).status();
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let real = dunce::canonicalize(tmp.path()).unwrap().join("real");
        std::fs::create_dir_all(real.join("Videos")).unwrap();
        let on_c = real.to_str().unwrap().strip_prefix("C:\\").expect("temp folder on C:");
        let ok = std::process::Command::new("net")
            .args(["use", "T:", r"\\localhost\C$", "/persistent:no"])
            .status()
            .unwrap()
            .success();
        assert!(ok, "could not map T:");
        let _mapped = Mapped;
        let alias = Path::new("T:\\").join(on_c);
        let resolved = dunce::canonicalize(&alias).unwrap();
        eprintln!("{} resolves to {}", alias.display(), resolved.display());
        assert_ne!(resolved, alias);
        assert_alias_keeps_links(tmp.path(), &alias);
    }

    /// Update a 0.3.x library opened as `alias`, then scan it.
    fn assert_alias_keeps_links(tmp: &Path, alias: &Path) {
        let app = legacy(tmp, &alias.join("Videos"));
        let settings = AppSettingsHandle::load(&app);
        assert!(matches!(
            run_if_needed(&app, &settings).unwrap(),
            MigrationOutcome::Migrated { .. }
        ));

        let h = db::open(alias).unwrap();
        rebuild_for_cross_os(&h, &settings).unwrap();
        let mut c = h.lock().unwrap();
        let path: String = c
            .query_row("SELECT master_path FROM segments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(path, "Videos/clip_F.MP4");

        // A scan now finds the same clip under the same id, so its clean-up
        // of rows it didn't see has nothing to delete.
        let root = h.archive_root().to_path_buf();
        let start_time = chrono::DateTime::from_timestamp_millis(1000).unwrap().naive_utc();
        let id = derive_segment_id("Videos/clip_F.MP4", start_time);
        let kind = crate::scan::naming::CameraKind::WolfBox;
        let trip = crate::model::Trip {
            id: derive_trip_id(id),
            start_time,
            end_time: start_time,
            segments: vec![crate::model::Segment {
                id,
                start_time,
                duration_s: 1.0,
                is_event: false,
                channels: vec![crate::model::Channel {
                    label: "Front".into(),
                    file_path: root.join("Videos/clip_F.MP4").to_string_lossy().into_owned(),
                    width: None,
                    height: None,
                    fps_num: None,
                    fps_den: None,
                    codec: None,
                    has_gpmd_track: false,
                }],
                gps_supported: true,
                camera_kind: kind,
                size_bytes: None,
                is_tombstone: false,
            }],
            camera_kind: kind,
            gps_supported: true,
            archive_only: false,
        };
        db::segments::persist_and_gc(&mut c, &[trip], 5000, &root).unwrap();
        assert_eq!(count(&c, "SELECT COUNT(*) FROM trips"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM tags t JOIN segments s ON s.id = t.segment_id"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM timelapse_jobs j JOIN trips t ON t.id = j.trip_id"), 1);
    }

    /// Startup works out each trip's GPS track before the ids change, so the
    /// tracks (a real foreign key to `trips`) have to move with them.
    #[test]
    fn trip_with_a_saved_gps_track_keeps_its_links() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = dunce::canonicalize(tmp.path()).unwrap().join("lib");
        let app = legacy(tmp.path(), &lib.join("Videos"));
        let settings = AppSettingsHandle::load(&app);
        assert!(matches!(
            run_if_needed(&app, &settings).unwrap(),
            MigrationOutcome::Migrated { .. }
        ));
        let h = db::open(&lib).unwrap();
        h.lock()
            .unwrap()
            .execute(
                "INSERT INTO trip_gps (trip_id, points_json, point_count, parser_version, created_at_ms)
                 VALUES (?1, '[]', 0, 1, 0)",
                [TRIP],
            )
            .unwrap();

        rebuild_for_cross_os(&h, &settings).unwrap();
        let c = h.lock().unwrap();
        assert_eq!(count(&c, "SELECT COUNT(*) FROM segments WHERE master_path = 'Videos/clip_F.MP4'"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM tags t JOIN segments s ON s.id = t.segment_id"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM trip_gps g JOIN trips t ON t.id = g.trip_id"), 1);
    }

    /// A 0.3.x library of a Wolf Box whose rear camera started both clips a
    /// second before the front one, so the clips' ids come from the rear file.
    /// The user tagged both and merged the two trips, which only leaves the
    /// other trip's id in `manual_trip_merges`.
    #[test]
    fn clips_another_camera_started_keep_their_tags_and_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = dunce::canonicalize(tmp.path()).unwrap().join("lib");
        let videos = lib.join("Videos");
        std::fs::create_dir_all(&videos).unwrap();
        let app = tmp.path().join("appdata");
        std::fs::create_dir_all(&app).unwrap();
        for name in ["100001_00_F", "100000_00_R", "110001_00_F", "110000_00_R"] {
            std::fs::write(videos.join(format!("2026_01_02_{name}.MP4")), b"").unwrap();
        }
        let old = db::open_at_path(&app.join("tripviewer.db"), &lib).unwrap();
        let mut trips = Vec::new();
        for hour in [10, 11] {
            let start = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap().and_hms_opt(hour, 0, 0).unwrap();
            let path = |file: &str| videos.join(format!("2026_01_02_{hour}{file}.MP4")).to_string_lossy().into_owned();
            let clip = derive_segment_id(&path("0000_00_R"), start);
            trips.push(derive_trip_id(clip).to_string());
            let c = old.lock().unwrap();
            c.execute(
                "INSERT INTO segments (id, trip_id, start_time_ms, duration_s, master_path, last_seen_ms)
                 VALUES (?1, ?2, ?3, 60.0, ?4, 0)",
                params![clip.to_string(), trips[0], start.and_utc().timestamp_millis(), path("0001_00_F")],
            )
            .unwrap();
            c.execute(
                "INSERT INTO tags (segment_id, name, category, source, created_ms) VALUES (?1, 'keep', 'user', 'user', 0)",
                [clip.to_string()],
            )
            .unwrap();
        }
        {
            let c = old.lock().unwrap();
            c.execute("INSERT INTO trips (id, start_time_ms, end_time_ms, last_seen_ms) VALUES (?1, 1000, 2000, 0)", [&trips[0]])
                .unwrap();
            c.execute("INSERT INTO manual_trip_merges VALUES (?1, ?2, 0)", params![trips[1], trips[0]]).unwrap();
        }
        drop(old);

        let settings = AppSettingsHandle::load(&app);
        assert!(matches!(run_if_needed(&app, &settings).unwrap(), MigrationOutcome::Migrated { .. }));
        let h = db::open(&lib).unwrap();
        rebuild_for_cross_os(&h, &settings).unwrap();
        let found = crate::scan::scan_folder_sync(&lib, &lib).unwrap().trips;
        assert_eq!(found.len(), 2, "apart, until merges are applied");
        let mut c = h.lock().unwrap();
        db::segments::persist_and_gc(&mut c, &found, 5000, &lib).unwrap();
        assert_eq!(count(&c, "SELECT COUNT(*) FROM tags t JOIN segments s ON s.id = t.segment_id"), 2);
        assert_eq!(count(&c, "SELECT COUNT(DISTINCT trip_id) FROM segments"), 1);
    }
}
