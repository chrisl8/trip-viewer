//! Changes a library at random, scans it again after every change, and checks
//! that nothing the user made or can't get back is lost. It uses the app's own
//! code for grouping, deleting, merging and saving.
//!
//! A failure prints its seed and every step. Turn what it found into a small
//! test of its own before fixing it.
//!
//! Not covered: renamed or moved files, saved routes, real video files, and
//! files deleted outside the app that a timelapse shows. Timelapses are
//! checked less once their trip lost all its clips. For both, see
//! KNOWN_BUGS.md.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{Duration, NaiveDate};
use rusqlite::params;
use uuid::Uuid;

use crate::db::segments::persist_and_gc;
use crate::db::DbHandle;
use crate::model::{derive_segment_id, Channel, Segment, Trip};
use crate::scan::grouping::DEFAULT_TRIP_GAP_SECONDS;
use crate::scan::naming::CameraKind;
use crate::timelapse::speed_curve::{deserialize_curve, serialize_curve, CurveSegment};
use crate::trips::merge::{merge_trips, TimelapseMergeStrategy};

const CLIPS: usize = 14;
const CLIP_S: f64 = 60.0;
const SEEDS: u64 = 400;
const STEPS: usize = 25;

/// The same numbers on every run and computer, so a failure can be repeated.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % limit
    }
}

/// Clip `n` of the made-up camera. Clips follow each other, except that there
/// is a break after every fifth, which starts a new trip.
fn clip(lib: &Library, n: usize) -> Segment {
    let start = (n as i64) * CLIP_S as i64 + (n as i64 / 5) * 3600;
    let name = format!("{n:02}.MP4");
    let start_time =
        NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap() + Duration::seconds(start);
    Segment {
        id: derive_segment_id(&name, start_time),
        start_time,
        duration_s: CLIP_S,
        is_event: false,
        channels: vec![Channel {
            label: "Front".into(),
            file_path: lib.dir.path().join(&name).to_string_lossy().into_owned(),
            width: None,
            height: None,
            fps_num: None,
            fps_den: None,
            codec: None,
            has_gpmd_track: false,
        }],
        camera_kind: CameraKind::WolfBox,
        gps_supported: false,
        size_bytes: None,
        is_tombstone: false,
    }
}

struct Library {
    dir: tempfile::TempDir,
    db: DbHandle,
    scans: i64,
    /// Clips whose file is there.
    present: BTreeSet<usize>,
    /// For each timelapse, by file name, the clips it shows.
    timelapses: BTreeMap<String, Vec<usize>>,
    /// Timelapses whose trip had no clips at some point, and those where it
    /// got some again after that. The library forgets which clips they show.
    outlived_clips: BTreeSet<String>,
    revived: BTreeSet<String>,
    /// Timelapses whose trip had no files at some point. Nothing keeps them
    /// lined up then.
    adrift: BTreeSet<String>,
    steps: Vec<String>,
}

impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory_with_root(dir.path()).unwrap();
        Self { dir, db, scans: 0, present: BTreeSet::new(), timelapses: BTreeMap::new(), outlived_clips: BTreeSet::new(), revived: BTreeSet::new(), adrift: BTreeSet::new(), steps: Vec::new() }
    }

    fn id(&self, n: usize) -> String {
        clip(self, n).id.to_string()
    }

    /// The trips as the scanner groups them, before hand merges.
    fn natural_trips(&self) -> Vec<Trip> {
        let clips = self.present.iter().map(|n| clip(self, *n)).collect();
        crate::scan::remerge_trips(clips, DEFAULT_TRIP_GAP_SECONDS)
    }

    fn scan(&mut self) {
        self.scans += 1;
        let trips = self.natural_trips();
        persist_and_gc(&mut self.db.lock().unwrap(), &trips, self.scans * 1000, self.dir.path()).unwrap();
    }

    /// The trip of every clip that has a row, deleted originals included.
    fn trip_of(&self) -> HashMap<usize, String> {
        let conn = self.db.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, trip_id FROM segments").unwrap();
        let rows: HashMap<String, String> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        (0..CLIPS).filter_map(|n| Some((n, rows.get(&self.id(n))?.clone()))).collect()
    }

    fn add(&mut self, n: usize) {
        std::fs::write(self.dir.path().join(format!("{n:02}.MP4")), b"clip").unwrap();
        self.present.insert(n);
        self.scan();
        self.db.lock().unwrap().execute(
            "INSERT INTO tags (segment_id, name, category, source, created_ms) VALUES (?1, 'keep', 'user', 'user', 0)",
            [self.id(n)],
        ).unwrap();
    }

    fn delete_in_app(&mut self, clips: &[usize]) {
        let ids: Vec<String> = clips.iter().map(|n| self.id(*n)).collect();
        let trash = |p: &std::path::Path| std::fs::remove_file(p).map_err(|e| e.to_string());
        let report =
            crate::tags::commands::delete_segments(&self.db, &ids, &HashMap::new(), true, true, &trash).unwrap();
        assert_eq!(report.failures.len(), 0);
        for n in clips {
            self.present.remove(n);
        }
        self.scan();
    }

    fn delete_outside(&mut self, clips: &[usize]) {
        for n in clips {
            std::fs::remove_file(self.dir.path().join(format!("{n:02}.MP4"))).unwrap();
            self.present.remove(n);
        }
        self.scan();
    }

    /// A finished timelapse of the trip's clips. Each clip has its own speed,
    /// so it can be recognized after the curve was moved.
    fn make_timelapse(&mut self, trip: &str) {
        let trip_of = self.trip_of();
        let shown: Vec<usize> = (0..CLIPS).filter(|n| trip_of.get(n).is_some_and(|t| t == trip)).collect();
        let curve: Vec<CurveSegment> = shown
            .iter()
            .enumerate()
            .map(|(i, n)| CurveSegment {
                concat_start: i as f64 * CLIP_S,
                concat_end: (i + 1) as f64 * CLIP_S,
                rate: *n as u32 + 1,
            })
            .collect();
        let file = format!("Timelapses/{trip}_{}.mp4", self.steps.len());
        self.db.lock().unwrap().execute(
            "INSERT INTO timelapse_jobs (trip_id, tier, channel, status, output_path, created_at_ms, speed_curve_json)
             VALUES (?1, '8x', 'F', 'done', ?2, 0, ?3)",
            params![trip, file, serialize_curve(&curve)],
        ).unwrap();
        self.timelapses.insert(file, shown);
    }

    /// Returns false if the app refuses, to protect an only copy.
    fn merge(&mut self, primary: &str, absorbed: &str) -> bool {
        let id = |t: &str| Uuid::parse_str(t).unwrap();
        let merged =
            merge_trips(&self.db, id(primary), &[id(absorbed)], TimelapseMergeStrategy::DiscardAll, None).is_ok();
        self.scan();
        merged
    }

    fn jobs(&self) -> Vec<(String, String, Vec<CurveSegment>)> {
        let conn = self.db.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT output_path, trip_id, speed_curve_json FROM timelapse_jobs ORDER BY 1").unwrap();
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, deserialize_curve(&r.get::<_, String>(2)?).unwrap()))
        });
        rows.unwrap().map(Result::unwrap).collect()
    }

    /// Everything a scan decides, to see that another one changes nothing.
    fn snapshot(&self) -> String {
        let mut trips: Vec<_> = self.trip_of().into_iter().collect();
        trips.sort();
        format!("{trips:?} {:?}", self.jobs())
    }

    fn check(&mut self) {
        let tagged: BTreeSet<String> = {
            let conn = self.db.lock().unwrap();
            let mut stmt = conn.prepare("SELECT segment_id FROM tags WHERE source = 'user'").unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        for n in &self.present {
            assert!(tagged.contains(&self.id(*n)), "clip {n} lost the user's tag");
        }

        let jobs = self.jobs();
        let trip_of = self.trip_of();
        for (file, shown) in &self.timelapses {
            let only_copy: Vec<_> = shown.iter().filter(|n| !self.present.contains(n)).collect();
            let job = jobs.iter().find(|(f, ..)| f == file);
            let known = job.is_some() || only_copy.is_empty() || self.revived.contains(file);
            assert!(known, "lost {file}, the only copy of clips {only_copy:?}");

            // If its clips are all in its trip, it must show each where it is.
            let Some((_, trip, curve)) = job else { continue };
            if !trip_of.values().any(|t| t == trip) {
                self.outlived_clips.insert(file.clone());
            } else if self.outlived_clips.contains(file) {
                self.revived.insert(file.clone());
            }
            if !self.present.iter().any(|n| trip_of[n] == *trip) {
                self.adrift.insert(file.clone());
            }
            let whole = shown.iter().all(|n| trip_of.get(n) == Some(trip));
            if !whole || self.adrift.contains(file) {
                continue;
            }
            let clips: Vec<usize> = (0..CLIPS).filter(|n| trip_of.get(n) == Some(trip)).collect();
            for part in curve {
                let n = part.rate as usize - 1;
                let at = clips.iter().position(|c| *c == n).unwrap() as f64 * CLIP_S;
                assert_eq!((part.concat_start, part.concat_end), (at, at + CLIP_S), "{file} shows clip {n} there");
            }
        }
        let known: BTreeSet<&String> = jobs.iter().map(|(f, ..)| f).collect();
        self.timelapses.retain(|file, _| known.contains(file));

        let before = self.snapshot();
        self.scan();
        assert_eq!(self.snapshot(), before, "scanning again changed something");
    }

    /// Deleting clips must not take the rest out of their trip. Every part
    /// that the scanner saw as one drive keeps its id, at least for its first
    /// clip that is left. (A hole in the middle can split off the rest.)
    fn check_still_together(&self, drives: &[Vec<usize>], before: &HashMap<usize, String>) {
        let now = self.trip_of();
        for drive in drives {
            if let Some(first) = drive.iter().find(|n| self.present.contains(n)) {
                // It may join a trip that existed, which loses nothing.
                assert!(before.values().any(|t| *t == now[first]), "clip {first} is in a new trip now");
            }
        }
    }

    fn step(&mut self, random: &mut Random) {
        let missing: Vec<usize> = (0..CLIPS).filter(|n| !self.present.contains(n)).collect();
        let present: Vec<usize> = self.present.iter().copied().collect();
        let before = self.trip_of();
        let trips: Vec<String> =
            present.iter().map(|n| before[n].clone()).collect::<BTreeSet<_>>().into_iter().collect();
        let drives: Vec<Vec<usize>> = self
            .natural_trips()
            .iter()
            .map(|t| present.iter().copied().filter(|n| t.segments.iter().any(|s| s.id.to_string() == self.id(*n))).collect())
            .collect();
        match random.below(10) {
            0..=3 if !missing.is_empty() => {
                let n = missing[random.below(missing.len())];
                self.steps.push(format!("add {n}"));
                self.add(n);
            }
            action @ 4..=6 if !present.is_empty() => {
                // Often the first clips of a trip, which give it its id.
                let at = random.below(present.len());
                let clips: Vec<usize> = present.iter().copied().skip(at).take(1 + random.below(3)).collect();
                let jobs = self.jobs();
                // The library can't know which clips a timelapse showed then.
                let shown = jobs.iter().any(|(file, ..)| clips.iter().any(|n| self.timelapses[file].contains(n)));
                if action == 6 && !shown {
                    self.steps.push(format!("delete {clips:?} outside the app"));
                    self.delete_outside(&clips);
                } else {
                    self.steps.push(format!("delete {clips:?} in the app"));
                    self.delete_in_app(&clips);
                }
                self.check_still_together(&drives, &before);
            }
            7..=8 if !trips.is_empty() => {
                let trip = trips[random.below(trips.len())].clone();
                let whole = before.iter().all(|(n, t)| *t != trip || self.present.contains(n));
                if whole && !self.jobs().iter().any(|(_, t, _)| *t == trip) {
                    self.steps.push(format!("make a timelapse of {trip}"));
                    self.make_timelapse(&trip);
                }
            }
            9 if trips.len() > 1 => {
                let first = |t: &String| present.iter().find(|n| before[n] == *t).copied();
                let mut two: Vec<String> = trips.clone();
                two.swap_remove(random.below(two.len()));
                two.truncate(2);
                if let [a, b] = &mut two[..] {
                    if first(b) < first(a) {
                        std::mem::swap(a, b);
                    }
                    let (a, b) = (a.clone(), b.clone());
                    let done = self.merge(&a, &b);
                    self.steps.push(format!("merge {b} into {a}: {done}"));
                }
            }
            _ => return,
        }
        self.check();
    }
}

fn run(seed: u64) {
    let mut lib = Library::new();
    let mut random = Random(seed.wrapping_mul(7919) + 1);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..STEPS {
            lib.step(&mut random);
        }
    }));
    if let Err(why) = result {
        eprintln!("Seed {seed} failed after:\n  {}", lib.steps.join("\n  "));
        std::panic::resume_unwind(why);
    }
}

#[test]
fn random_changes_never_lose_anything() {
    // RESCAN_SEED=20 repeats one, RESCAN_SEEDS=20000 tries many more.
    let env = |name| std::env::var(name).ok().and_then(|s| s.parse::<u64>().ok());
    if let Some(seed) = env("RESCAN_SEED") {
        return run(seed);
    }
    let seeds = env("RESCAN_SEEDS").unwrap_or(SEEDS);
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get() as u64 / 2).clamp(1, 8);
    std::thread::scope(|scope| {
        for first in 0..threads {
            scope.spawn(move || (first..seeds).step_by(threads as usize).for_each(run));
        }
    });
}
