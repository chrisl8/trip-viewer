//! GPS log of 70mai cameras that keep it outside the clips (A410).
//!
//! The camera writes hidden text files, `GPSData000001.txt` and so on, to the
//! root of the card. Each is a fixed-size ring that it overwrites, so an
//! import saves the rows into `<archive>/GPS/70mai-YYYY-MM.txt`, one file per
//! month of clips, in the same format:
//!
//! ```text
//! $V02
//! gSeekPos=    6913501
//! 1797553378,A,45.500000,10.500000,29788,701,10,-231,156,NO20261218-092259-008512F,0,0,0
//! ```
//!
//! Fields: Unix-like time, fix status, latitude, longitude, heading
//! (1/100°), speed (cm/s), three accelerometer values, clip name, three unknowns. There
//! is about one row per second, but some are missing.
//!
//! ### Timing
//!
//! Checked against one A410 with 1495 logged clips, and one real clip's
//! picture:
//!
//! - The time is whole hours off, and the clip names' clock also drifts about
//!   a second a day, so only times within a clip can be compared directly.
//! - A clip's first row is written as the clip starts, unless rows are missing
//!   or the camera is still finding satellites. The end of the clip before it,
//!   or else the clips around it, gives the delay.
//! - The log matches the picture: a sharp turn lined up to within half a
//!   second. The burned-in overlay is 2 to 3 s late, so don't time against it.
//! - Until the clock is set, rows carry a time in 1999.

use crate::error::AppError;
use crate::model::GpsPoint;
use chrono::NaiveDateTime;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;
use walkdir::WalkDir;

/// How far above a clip the log can be: `<card>/Normal/Front/clip.MP4`.
const MAX_PARENTS: usize = 4;
const DAY_S: i64 = 86_400;
/// Below this, a late first row is clock jitter rather than a missing fix.
const MIN_DELAY_S: i64 = 3;
const MAX_DELAY_S: i64 = 1800;

#[derive(Debug, Clone, PartialEq)]
struct Row {
    time: i64,
    lat: f64,
    lon: f64,
    heading_deg: f64,
    speed_mps: f64,
}

/// A clip's rows in time order, and its name's time.
struct Clip {
    named: i64,
    rows: Vec<Row>,
}

#[derive(Default)]
struct Log {
    /// Keyed by clip name without the channel letter.
    clips: HashMap<String, Clip>,
}

/// `NO20261218-092259-008512F` → its key and the time in it.
/// The A810 writes the full filename (`…B.MP4`), while the A410 leaves the
/// extension out. Removing it here lets both reading and importing use the
/// same key for the front and rear clips of a recording.
fn clip_key(name: &str) -> Option<(&str, NaiveDateTime)> {
    // Accept only the two MP4 spellings the A810 logs use; the checks below
    // still reject other extensions and malformed names.
    let name = name
        .strip_suffix(".MP4")
        .or_else(|| name.strip_suffix(".mp4"))
        .unwrap_or(name);
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !name.is_ascii() || name.len() < 20 {
        return None;
    }
    let (prefix, serial) = (&name[..2], &name[18..name.len() - 1]);
    if !prefix.bytes().all(|b| b.is_ascii_uppercase())
        || &name[17..18] != "-"
        || !digits(serial)
        || !name.ends_with(|c: char| c.is_ascii_uppercase())
    {
        return None;
    }
    let named = NaiveDateTime::parse_from_str(&name[2..17], "%Y%m%d-%H%M%S").ok()?;
    Some((&name[..name.len() - 1], named))
}

/// The clip name in a log line, if the line is complete.
fn line_clip(line: &str) -> Option<&str> {
    let fields: Vec<&str> = line.split(',').collect();
    (fields.len() == 13 && clip_key(fields[9]).is_some()).then(|| fields[9])
}

fn parse_row(line: &str) -> Option<Row> {
    let f: Vec<&str> = line.split(',').collect();
    let number = |i: usize| f.get(i)?.parse::<f64>().ok().filter(|v| v.is_finite());
    let (lat, lon) = (number(2)?, number(3)?);
    if f[1] != "A" || lat.abs() > 90.0 || lon.abs() > 180.0 || (lat == 0.0 && lon == 0.0) {
        return None;
    }
    Some(Row {
        time: f[0].parse().ok()?,
        lat,
        lon,
        heading_deg: (number(4)? / 100.0).rem_euclid(360.0),
        speed_mps: (number(5)? / 100.0).max(0.0),
    })
}

impl Log {
    fn parse(text: &str) -> Log {
        let mut log = Log::default();
        for line in text.lines().map(str::trim) {
            let Some((key, named)) = line_clip(line).and_then(clip_key) else {
                continue;
            };
            if let Some(row) = parse_row(line) {
                log.clips
                    .entry(key.to_string())
                    .or_insert_with(|| Clip { named: named.and_utc().timestamp(), rows: vec![] })
                    .rows
                    .push(row);
            }
        }
        for clip in log.clips.values_mut() {
            clip.rows = in_time_order(std::mem::take(&mut clip.rows), clip.named);
        }
        log
    }

    /// Seconds from the start of the clip to its first row.
    fn first_row_delay(&self, clip: &Clip) -> i64 {
        if let Some(delay) = self.delay_after_previous(clip) {
            return delay;
        }
        let offset = |c: &Clip| c.rows.first().map(|r| r.time - c.named);
        let Some(own) = offset(clip) else { return 0 };
        let mut nearby: Vec<i64> = self
            .clips
            .values()
            .filter(|c| (c.named - clip.named).abs() <= DAY_S)
            .filter_map(offset)
            .filter(|o| (o - own).abs() <= MAX_DELAY_S)
            .collect();
        if nearby.len() < 4 {
            return 0;
        }
        nearby.sort_unstable();
        let delay = own - nearby[nearby.len() / 2];
        if delay < MIN_DELAY_S { 0 } else { delay }
    }

    /// The same, when the clip before it ran right up to this one. Its first
    /// and last rows must span the time between the two names, which rules out
    /// a pause in recording and rows missing from either end.
    fn delay_after_previous(&self, clip: &Clip) -> Option<i64> {
        let previous = self
            .clips
            .values()
            .filter(|c| c.named < clip.named && !c.rows.is_empty())
            .max_by_key(|c| c.named)?;
        let start = previous.rows.last()?.time + 1;
        let length = start - previous.rows.first()?.time;
        let delay = clip.rows.first()?.time - start;
        ((clip.named - previous.named - length).abs() <= 1 && (0..=MAX_DELAY_S).contains(&delay))
            .then_some(delay)
    }

    fn points(&self, key: &str) -> Vec<GpsPoint> {
        let Some(clip) = self.clips.get(key) else {
            return vec![];
        };
        let Some(first) = clip.rows.first() else {
            return vec![];
        };
        let start = first.time as f64 - self.first_row_delay(clip) as f64;
        clip.rows
            .iter()
            .map(|row| GpsPoint {
                t_offset_s: row.time as f64 - start,
                lat: row.lat,
                lon: row.lon,
                speed_mps: row.speed_mps,
                heading_deg: row.heading_deg,
                altitude_m: 0.0,
                fix_ok: true,
            })
            .collect()
    }
}

/// Sort rows by time and drop repeats. Rows from before the clock was set
/// keep their own spacing and are moved to end just before the first good one.
fn in_time_order(rows: Vec<Row>, named: i64) -> Vec<Row> {
    let (good, bad): (Vec<Row>, Vec<Row>) = rows
        .into_iter()
        .partition(|r| (r.time - named).abs() <= 2 * DAY_S);
    let tidy = |mut rows: Vec<Row>| {
        rows.sort_by_key(|r| r.time);
        rows.dedup_by_key(|r| r.time);
        rows
    };
    let good = tidy(good);
    // A wrong time in the future is a glitch, not an unset clock.
    let mut early = tidy(bad.into_iter().filter(|r| r.time < named).collect());
    if let (Some(last), Some(first)) = (early.last(), good.first()) {
        let shift = first.time - 1 - last.time;
        early.iter_mut().for_each(|r| r.time += shift);
    }
    early.extend(good);
    early
}

/// The GPS points of `clip`, from a log near it. Empty when there is none.
pub(super) fn points_for_clip(clip: &Path) -> Result<Vec<GpsPoint>, AppError> {
    // The log has the camera's name for the clip, without an import's number.
    let stem = clip.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let stem = stem.split_once('_').map_or(stem, |(name, _)| name);
    let Some((key, named)) = clip_key(stem) else {
        return Ok(vec![]);
    };
    let mut best = Vec::new();
    for dir in clip.ancestors().skip(1).take(MAX_PARENTS) {
        let saved = dir.join("GPS").join(month_file(named));
        let logs = saved.is_file().then_some(saved);
        for path in logs.into_iter().chain(logs_in(dir)) {
            let points = read_cached(&path)?.points(key);
            if points.len() > best.len() {
                best = points;
            }
        }
    }
    // Older imports into some fork libraries treated GPS logs as unknown files
    // and moved them to `Other/`. Look there only if the usual places had no
    // route, so normal lookups don't read those folders.
    if best.is_empty() {
        for dir in clip.ancestors().skip(1).take(MAX_PARENTS) {
            // `logs_in` still checks the GPSData name and header, ignoring
            // unrelated files that may also be stored in `Other/`.
            for path in logs_in(&dir.join("Other")) {
                let points = read_cached(&path)?.points(key);
                if points.len() > best.len() {
                    best = points;
                }
            }
        }
    }
    Ok(best)
}

fn month_file(named: NaiveDateTime) -> String {
    format!("70mai-{}.txt", named.format("%Y-%m"))
}

/// Is this a camera's GPS log, going by its name and first line?
pub(crate) fn is_log(path: &Path) -> bool {
    let named_like_one = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        let n = n.to_ascii_lowercase();
        n.starts_with("gpsdata") && n.ends_with(".txt")
    });
    let mut head = [0u8; 2];
    named_like_one
        && fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok()
        && &head == b"$V"
}

fn logs_in(dir: &Path) -> Vec<PathBuf> {
    let mut logs: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_log(p))
        .collect();
    logs.sort();
    logs
}

type Cached = (SystemTime, u64, Arc<Log>);
static CACHE: LazyLock<Mutex<HashMap<PathBuf, Cached>>> = LazyLock::new(Default::default);

/// A trip's clips are read in parallel and share a log, so keep it parsed. The
/// lock is held while parsing, so that only one of them does the work.
fn read_cached(path: &Path) -> Result<Arc<Log>, AppError> {
    let meta = fs::metadata(path)?;
    let modified = meta.modified()?;
    let mut cache = CACHE
        .lock()
        .map_err(|_| AppError::Internal("GPS log cache poisoned".into()))?;
    if let Some((m, len, log)) = cache.get(path) {
        if *m == modified && *len == meta.len() {
            return Ok(log.clone());
        }
    }
    let log = Arc::new(Log::parse(&String::from_utf8_lossy(&fs::read(path)?)));
    if cache.len() >= 8 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (modified, meta.len(), log.clone()));
    Ok(log)
}

/// Copy the GPS logs on `source` into the archive, keeping what earlier
/// imports saved. Returns how many rows were new, or `None` without a log.
pub(crate) fn save_logs(source: &Path, archive_root: &Path) -> Result<Option<usize>, AppError> {
    let mut logs: Vec<PathBuf> = WalkDir::new(source)
        .max_depth(MAX_PARENTS)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file() && is_log(e.path()))
        .map(|e| e.into_path())
        .collect();
    // The user may have picked a folder inside the card, such as `Normal`.
    for dir in source.ancestors().skip(1).take(MAX_PARENTS - 1) {
        logs.extend(logs_in(dir));
    }
    if logs.is_empty() {
        return Ok(None);
    }

    let mut months: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in &logs {
        for line in String::from_utf8_lossy(&fs::read(path)?).lines().map(str::trim) {
            if let Some((_, named)) = line_clip(line).and_then(clip_key) {
                months.entry(month_file(named)).or_default().push(line.to_string());
            }
        }
    }

    let dir = archive_root.join("GPS");
    fs::create_dir_all(&dir)?;
    let mut added = 0;
    for (name, lines) in months {
        let dest = dir.join(name);
        let mut text = match fs::read(&dest) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "$V02\n".to_string(),
            Err(e) => return Err(e.into()),
        };
        let mut seen: HashSet<String> = text.lines().map(str::to_string).collect();
        let before = added;
        for line in lines {
            if !seen.contains(&line) {
                text.push_str(&line);
                text.push('\n');
                seen.insert(line);
                added += 1;
            }
        }
        if added > before {
            let tmp = dest.with_extension("tmp");
            let mut file = fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &dest)?;
        }
    }
    Ok(Some(added))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TZ: i64 = -9 * 3600;

    fn named(clip: &str) -> i64 {
        clip_key(clip).unwrap().1.and_utc().timestamp()
    }

    fn line(time: i64, lat: f64, clip: &str) -> String {
        format!("{time},A,{lat:.6},10.500000,12000,1000,1,-2,3,{clip},0,0,0\n")
    }

    /// Rows once a second from `delay` seconds into the clip.
    fn rows(clip: &str, delay: i64, count: i64) -> String {
        (0..count)
            .map(|i| line(named(clip) + TZ + delay + i, 45.5 + i as f64 * 1e-4, clip))
            .collect()
    }

    fn clip(minute: u32) -> String {
        format!("NO20260110-10{minute:02}00-0000{minute:02}F")
    }

    fn key(name: &str) -> &str {
        clip_key(name).unwrap().0
    }

    #[test]
    fn rows_become_points_on_the_video_clock() {
        let name = clip(0);
        let points = Log::parse(&rows(&name, 0, 3)).points(key(&name));
        assert_eq!(points.len(), 3);
        assert_eq!(points[0].t_offset_s, 0.0);
        assert_eq!(points[2].t_offset_s, 2.0);
        assert_eq!((points[0].lat, points[0].lon), (45.5, 10.5));
        assert_eq!((points[0].speed_mps, points[0].heading_deg), (10.0, 120.0));
    }

    #[test]
    fn a_late_fix_is_measured_against_neighbouring_clips() {
        let mut text: String = (1..6).map(|m| rows(&clip(m), 12, 50)).collect();
        text += &rows(&clip(0), 12 + 40, 10);
        let log = Log::parse(&text);
        assert_eq!(log.points(key(&clip(0)))[0].t_offset_s, 40.0);
        // The 12 s that all of them share is only clock drift.
        assert_eq!(log.points(key(&clip(3)))[0].t_offset_s, 0.0);
    }

    #[test]
    fn a_few_missing_rows_are_measured_from_the_end_of_the_previous_clip() {
        let first_offset = |previous_rows: i64| {
            let text = rows(&clip(0), 0, previous_rows) + &rows(&clip(1), 2, 58);
            Log::parse(&text).points(key(&clip(1)))[0].t_offset_s
        };
        assert_eq!(first_offset(60), 2.0);
        // The previous clip stops early, so it doesn't show where this began.
        assert_eq!(first_offset(50), 0.0);
    }

    #[test]
    fn rows_from_before_the_clock_was_set_lead_into_the_good_ones() {
        let name = clip(0);
        let good = named(&name) + TZ + 2;
        let text = line(943_919_899, 45.1, &name)
            + &line(943_919_900, 45.2, &name)
            + &line(good, 45.3, &name)
            + &line(1_889_323_759, 45.9, &name)
            + &line(good + 1, 45.4, &name);
        let points = Log::parse(&text).points(key(&name));
        let lats: Vec<f64> = points.iter().map(|p| p.lat).collect();
        assert_eq!(lats, [45.1, 45.2, 45.3, 45.4]);
        assert_eq!(points[3].t_offset_s - points[0].t_offset_s, 3.0);
    }

    #[test]
    fn damaged_lines_and_missing_fixes_are_skipped() {
        let name = clip(0);
        let good = line(named(&name), 45.5, &name);
        let text = format!(
            "$V02\ngSeekPos=  1\n5.5,10.5,1,1,1,1,1,{name},0,0,0\n{}{}{good}{}",
            good.replace(",A,", ",V,"),
            good.replace("45.500000,10.500000", "0.000000,0.000000"),
            &good[..40],
        );
        assert_eq!(Log::parse(&text).points(key(&name)).len(), 1);
    }

    #[test]
    fn finds_the_log_on_a_card_for_front_and_rear() {
        let card = tempfile::tempdir().unwrap();
        let name = clip(0);
        let text = format!("$V02\n{}", rows(&name, 0, 5));
        fs::write(card.path().join("GPSData000001.txt"), text).unwrap();
        let front = card.path().join("Normal/Front").join(format!("{name}.MP4"));
        let rear = card.path().join("Normal/Back").join(format!("{}B.MP4", key(&name)));
        assert_eq!(points_for_clip(&front).unwrap().len(), 5);
        assert_eq!(points_for_clip(&rear).unwrap().len(), 5);
        let copy = front.with_file_name(format!(
            "{}_1.MP4",
            front.file_stem().unwrap().to_str().unwrap()
        ));
        assert_eq!(points_for_clip(&copy).unwrap().len(), 5);
        let other = card.path().join(format!("{}.MP4", clip(1)));
        assert!(points_for_clip(&other).unwrap().is_empty());
    }

    #[test]
    fn imports_add_to_the_saved_log_after_the_camera_overwrites_its_own() {
        let card = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        assert_eq!(save_logs(card.path(), archive.path()).unwrap(), None);
        assert!(!archive.path().join("GPS").exists());

        let log = card.path().join("GPSData000001.txt");
        fs::write(&log, format!("$V02\n{}", rows(&clip(0), 0, 5))).unwrap();
        assert_eq!(save_logs(card.path(), archive.path()).unwrap(), Some(5));
        assert_eq!(save_logs(card.path(), archive.path()).unwrap(), Some(0));

        let next_month = "NO20260201-100000-000099F";
        let text = format!("$V02\n{}{}", rows(&clip(1), 0, 7), rows(next_month, 0, 2));
        fs::write(&log, text).unwrap();
        let inner = card.path().join("Normal/Front");
        fs::create_dir_all(&inner).unwrap();
        assert_eq!(save_logs(&inner, archive.path()).unwrap(), Some(9));

        let videos = archive.path().join("Videos");
        for (name, count) in [(clip(0), 5), (clip(1), 7), (next_month.to_string(), 2)] {
            let points = points_for_clip(&videos.join(format!("{name}.MP4"))).unwrap();
            assert_eq!(points.len(), count, "{name}");
        }
    }

    #[test]
    fn a810_logs_with_video_extensions_are_read_and_imported() {
        let card = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        // The A810 reference log includes the video extension. Cover both
        // spellings and a void fix, which must still be skipped.
        let text = concat!(
            "$V02\n",
            "1779158456,A,40.759531,29.932674,20500,0,-85,1,44,NO20260519-134050-000000B.MP4,0,0,0\n",
            "1779158457,A,40.759531,29.932674,20500,0,-92,2,43,NO20260519-134050-000000B.MP4,0,0,0\n",
            "1779158459,A,40.759531,29.932674,20500,0,-80,4,37,NO20260519-134050-000000B.mp4,0,0,0\n",
            "1779158460,V,0.000000,0.000000,0,0,0,0,0,NO20260519-134050-000000B.MP4,0,0,0\n",
        );
        fs::write(card.path().join("GPSData000001.txt"), text).unwrap();
        let videos = card.path().join("Normal/Front");
        fs::create_dir_all(&videos).unwrap();
        // Front and rear clips of the same recording share the route.
        for name in ["NO20260519-134050-000000F.MP4", "NO20260519-134050-000000B.MP4"] {
            let points = points_for_clip(&videos.join(name)).unwrap();
            assert_eq!(points.len(), 3);
            assert_eq!((points[0].lat, points[0].lon), (40.759531, 29.932674));
            assert_eq!(points[2].t_offset_s, 3.0);
        }
        // Import keeps the rows before anything is deleted, without
        // duplicating them when the same card is imported again.
        assert_eq!(save_logs(card.path(), archive.path()).unwrap(), Some(4));
        assert_eq!(save_logs(card.path(), archive.path()).unwrap(), Some(0));
        let imported = archive.path().join("Videos/NO20260519-134050-000000F.MP4");
        assert_eq!(points_for_clip(&imported).unwrap().len(), 3);

        // Existing A410 logs and clips are unchanged; other extensions or a
        // repeated extension remain invalid.
        assert_eq!(clip_key("NO20260519-134050-000000B"), clip_key("NO20260519-134050-000000B.MP4"));
        assert!(clip_key("NO20260519-134050-000000B.txt").is_none());
        assert!(clip_key("NO20260519-134050-000000B.MP4.MP4").is_none());
    }

    #[test]
    fn reads_legacy_gps_logs_from_other_folder() {
        let archive = tempfile::tempdir().unwrap();
        let other = archive.path().join("Other");
        fs::create_dir_all(&other).unwrap();
        // An unrelated file must not become a GPS log just by being named
        // like one; the valid log beside it is what older imports misplaced.
        fs::write(other.join("GPSData000000.txt"), "not a GPS log").unwrap();
        let name = clip(0);
        fs::write(other.join("GPSData000001.txt"), format!("$V02\n{}", rows(&format!("{name}.MP4"), 0, 2))).unwrap();
        let video = archive.path().join("Videos").join(format!("{name}.MP4"));
        assert_eq!(points_for_clip(&video).unwrap().len(), 2);

        // A route in the usual location still wins over the legacy fallback.
        let saved = archive.path().join("GPS");
        fs::create_dir_all(&saved).unwrap();
        fs::write(saved.join(month_file(clip_key(&name).unwrap().1)), format!("$V02\n{}", rows(&name, 0, 3))).unwrap();
        assert_eq!(points_for_clip(&video).unwrap().len(), 3);
    }
}
