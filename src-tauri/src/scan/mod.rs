pub mod errors;
pub mod grouping;
pub mod naming;
pub mod viofo;
pub mod walker;

use crate::error::AppError;
use crate::metadata::{cache::MetadataCache, mp4_probe};
use crate::model::{ChannelMeta, ScanError, ScanResult, Segment, Trip};
use crate::scan::errors::classify;
use crate::scan::grouping::{GroupingInput, DEFAULT_TRIP_GAP_SECONDS};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

/// Best-effort read of file size and last-modified time. Returns `(None, None)`
/// if the path is gone or unreadable — these fields are decorative, not load-bearing.
fn file_stats(path: &Path) -> (Option<u64>, Option<i64>) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (None, None);
    };
    let size = Some(meta.len());
    let modified = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .map(|dt| dt.timestamp_millis());
    (size, modified)
}

fn make_scan_error(path: &Path, err: &AppError) -> ScanError {
    let (size_bytes, modified_ms) = file_stats(path);
    let mut c = classify(err);
    // The parser's own error for these depends on the bytes it stumbles over.
    let repairable = matches!(err, AppError::Parse(_)) && crate::repair::is_unfinished(path);
    if repairable {
        c.kind = crate::model::ScanErrorKind::Mp4MoovMissing;
        c.message = "The camera was interrupted while writing this clip. A repair can probably recover it.".into();
    }
    ScanError {
        path: path.to_string_lossy().into_owned(),
        kind: c.kind,
        repairable,
        message: c.message,
        detail: c.detail,
        size_bytes,
        modified_ms,
    }
}

/// Is this the small copy a 70mai A410 makes of each front clip? Versions up to
/// 0.8.0 imported them, usually as `…F_1.MP4`. They are 640x360 H.264, and the
/// real clips are HEVC. Goes by the video, because `_1` can be a real clip too.
pub(crate) fn is_camera_preview(path: &Path, probe: impl Fn(&Path) -> Result<ChannelMeta, AppError>) -> bool {
    // About 11 MB a minute. Skips opening most real clips a second time.
    const MAX_BYTES: u64 = 100_000_000;
    std::fs::metadata(path).is_ok_and(|m| m.len() <= MAX_BYTES)
        && probe(path).is_ok_and(|m| m.codec == "h264" && m.height < 720)
}

#[tauri::command]
pub async fn scan_folder(
    path: String,
    slot: tauri::State<'_, crate::archive::ArchiveSlot>,
    settings: tauri::State<'_, crate::app_settings::AppSettingsHandle>,
    app: tauri::AppHandle,
) -> Result<ScanResult, AppError> {
    let db = crate::archive::require_db(&slot)?;
    let archive_root = db.archive_root().to_path_buf();
    // Saving a scan deletes rows it doesn't recognize, so never do it on a
    // library whose update to the current ids hasn't gone through.
    if !crate::migration_v2::is_rebuilt(&settings, &archive_root) {
        crate::migration_v2::rebuild_for_cross_os(&db, &settings).map_err(|e| {
            AppError::Internal(format!(
                "This library couldn't be updated for this version of Trip Viewer, \
                 so it wasn't scanned. Nothing was changed. ({e})"
            ))
        })?;
    }
    if let Ok(app_data_dir) = tauri::Manager::path(&app).app_data_dir() {
        // Before the scan, so that it shows the trips as they should be.
        if let Err(e) = crate::restore_lost::run(&app_data_dir, &db) {
            eprintln!("[restore] will try again at the next scan: {e}");
        }
    }
    let mut result = scan_folder_sync(Path::new(&path), &archive_root)?;
    let scan_started_ms = chrono::Utc::now().timestamp_millis();
    // Persistence is best-effort; a DB failure must not block the user
    // from seeing their scan results, they just won't have tags yet.
    // We swap in the merge-applied trip list so the frontend renders
    // the same view the DB now has: natural trips that match a
    // `manual_trip_merges` directive get folded into their primary.
    if let Ok(mut conn) = db.lock() {
        match crate::db::segments::persist_and_gc(
            &mut conn,
            &result.trips,
            scan_started_ms,
            &archive_root,
        ) {
            Ok(merged) => {
                result.trips = merged;
                let clips = result.trips.iter().flat_map(|t| &t.segments);
                crate::gps::cache::prune(
                    &archive_root,
                    clips.filter_map(|s| Some(s.channels.first()?.file_path.as_str())),
                );
            }
            Err(e) => eprintln!("[db] persist_and_gc failed: {e}"),
        }
        // Hydrate tombstones (segments whose originals were deleted but
        // whose trip's timelapse archive remains). The scanner only
        // sees real files on disk; tombstones live only in the DB.
        // Inserting them into each trip's segments by start_time lets
        // the timeline render hatched gaps and the player auto-switch
        // to a tier across the deleted spans.
        let trip_ids: Vec<String> = result.trips.iter().map(|t| t.id.to_string()).collect();
        match crate::db::segments::load_tombstones_for_trips(&conn, &trip_ids) {
            Ok(by_trip) => {
                for trip in result.trips.iter_mut() {
                    if let Some(extras) = by_trip.get(&trip.id.to_string()) {
                        if extras.is_empty() {
                            continue;
                        }
                        trip.segments.extend(extras.iter().cloned());
                        trip.segments.sort_by_key(|s| s.start_time);
                    }
                }
            }
            Err(e) => eprintln!("[db] load_tombstones_for_trips failed: {e}"),
        }
    }
    Ok(result)
}

pub fn scan_folder_sync(root: &Path, archive_root: &Path) -> Result<ScanResult, AppError> {
    if !root.is_dir() {
        return Err(AppError::Internal(format!(
            "not a directory: {}",
            root.display()
        )));
    }

    let cache = MetadataCache::load(archive_root);
    let probe = |path: &Path| match &cache {
        Some(cache) => cache.probe(path),
        None => mp4_probe::probe(path),
    };
    let files = walker::find_video_files(root);
    eprintln!(
        "scan_folder: found {} video files under {}",
        files.len(),
        root.display()
    );

    // Stage 1: parse filenames. Files we can't parse go to scan errors.
    let mut parsed_inputs: Vec<GroupingInput> = Vec::with_capacity(files.len());
    let mut errors: Vec<ScanError> = Vec::new();
    let mut previews = 0;
    for file in files {
        let _name = match file.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };
        match naming::parse_path(&file) {
            Ok(parsed)
                if parsed.camera_kind == naming::CameraKind::Mai70 && is_camera_preview(&file, probe) =>
            {
                previews += 1;
            }
            Ok(parsed) => parsed_inputs.push(GroupingInput { path: file, parsed }),
            Err(e) => errors.push(make_scan_error(&file, &e)),
        }
    }

    if previews > 0 {
        eprintln!("scan_folder: ignored {previews} small previews made by the camera");
    }

    // Stage 2: group parsed files into segments and trips. Any channel
    // count (1–N) is accepted. archive_root threads through so segment
    // UUIDs can be derived from archive-relative paths — same UUID on
    // every OS for the same file inside the same archive.
    let group_out = grouping::group(parsed_inputs, DEFAULT_TRIP_GAP_SECONDS, archive_root);
    let mut trips = group_out.trips;

    // Stage 3: parallel probe every channel file → fill metadata + real
    // durations. The master (first channel in canonical order) provides
    // the segment duration.
    let segment_paths: Vec<Vec<PathBuf>> = trips
        .iter()
        .flat_map(|t| t.segments.iter())
        .map(|seg| {
            seg.channels
                .iter()
                .map(|c| PathBuf::from(&c.file_path))
                .collect()
        })
        .collect();

    let probe_outcomes: Vec<SegmentProbe> = segment_paths
        .par_iter()
        .map(|paths| probe_segment(paths, probe))
        .collect();

    // Only some Thinkware models record GPS, so look inside each clip.
    trips
        .par_iter_mut()
        .flat_map(|t| t.segments.par_iter_mut())
        .filter(|seg| seg.camera_kind == naming::CameraKind::Thinkware)
        .for_each(|seg| {
            seg.gps_supported = seg
                .channels
                .first()
                .is_some_and(|c| crate::gps::thinkware::has_gps_track(Path::new(&c.file_path)));
        });

    // Apply probe outcomes to segments.
    {
        let seg_iter = trips.iter_mut().flat_map(|t| t.segments.iter_mut());
        for (seg, probe) in seg_iter.zip(probe_outcomes.iter()) {
            if let Some(d) = probe.master_duration {
                seg.duration_s = d;
            }
            seg.size_bytes = probe.size_bytes;
            for (ch, pch) in seg.channels.iter_mut().zip(probe.channels.iter()) {
                ch.width = pch.width;
                ch.height = pch.height;
                ch.fps_num = pch.fps_num;
                ch.fps_den = pch.fps_den;
                ch.codec = pch.codec.clone();
                ch.has_gpmd_track = pch.has_gpmd_track;
            }
        }
    }
    for probe in probe_outcomes {
        errors.extend(probe.errors);
    }

    // Stage 4: re-run trip merging with real durations. The stub 180s
    // assumption may have mis-merged short event segments.
    let all_segments: Vec<Segment> = trips.into_iter().flat_map(|t| t.segments).collect();
    let final_trips = remerge_trips(all_segments, DEFAULT_TRIP_GAP_SECONDS);

    if let Some(cache) = cache {
        cache.finish(root == archive_root);
    }
    Ok(ScanResult {
        trips: final_trips,
        errors,
    })
}

#[derive(Debug, Clone, Default)]
struct ProbedChannel {
    width: Option<u32>,
    height: Option<u32>,
    fps_num: Option<u32>,
    fps_den: Option<u32>,
    codec: Option<String>,
    has_gpmd_track: bool,
}

#[derive(Debug, Default)]
struct SegmentProbe {
    /// Duration of the master channel (first in canonical order).
    master_duration: Option<f64>,
    channels: Vec<ProbedChannel>,
    errors: Vec<ScanError>,
    /// Sum of `fs::metadata.len()` across every channel file in the
    /// segment. `None` only if every file failed to stat.
    size_bytes: Option<u64>,
}

fn probe_segment(
    paths: &[PathBuf],
    probe: impl Fn(&Path) -> Result<ChannelMeta, AppError>,
) -> SegmentProbe {
    let mut out = SegmentProbe::default();
    let mut size_total: u64 = 0;
    let mut any_size = false;
    for (idx, path) in paths.iter().enumerate() {
        if let Ok(meta) = std::fs::metadata(path) {
            size_total = size_total.saturating_add(meta.len());
            any_size = true;
        }
        match probe(path) {
            Ok(meta) => {
                if idx == 0 {
                    out.master_duration = Some(meta.duration_s);
                }
                out.channels.push(ProbedChannel {
                    width: Some(meta.width),
                    height: Some(meta.height),
                    fps_num: Some(meta.fps_num),
                    fps_den: Some(meta.fps_den),
                    codec: Some(meta.codec),
                    has_gpmd_track: meta.has_gpmd_track,
                });
            }
            Err(e) => {
                out.errors.push(make_scan_error(path, &e));
                out.channels.push(ProbedChannel::default());
            }
        }
    }
    if any_size {
        out.size_bytes = Some(size_total);
    }
    out
}

pub(crate) fn remerge_trips(segments: Vec<Segment>, trip_gap_s: i64) -> Vec<Trip> {
    let mut segments = segments;
    segments.sort_by_key(|s| s.start_time);

    let mut trips: Vec<Trip> = Vec::new();
    let mut current: Vec<Segment> = Vec::new();
    let mut current_end: Option<NaiveDateTime> = None;

    for seg in segments {
        let seg_start = seg.start_time;
        let duration = if seg.duration_s > 0.0 {
            seg.duration_s
        } else {
            180.0
        };
        let seg_end = seg_start + Duration::seconds(duration as i64);

        match current_end {
            None => {
                current.push(seg);
                current_end = Some(seg_end);
            }
            Some(prev_end) => {
                let prev = current.last().expect("current_end implies a segment");
                if grouping::starts_new_trip(prev, prev_end, &seg, trip_gap_s) {
                    trips.push(close_trip(std::mem::take(&mut current)));
                }
                current.push(seg);
                current_end = Some(seg_end);
            }
        }
    }
    if !current.is_empty() {
        trips.push(close_trip(current));
    }
    trips
}

fn close_trip(segments: Vec<Segment>) -> Trip {
    let start_time = segments
        .first()
        .expect("close_trip on non-empty")
        .start_time;
    let last = segments.last().expect("close_trip on non-empty");
    let last_duration = if last.duration_s > 0.0 {
        last.duration_s
    } else {
        180.0
    };
    let end_time = last.start_time + Duration::seconds(last_duration as i64);
    let id = crate::model::derive_trip_id(segments[0].id);
    let camera_kind = segments[0].camera_kind;
    let gps_supported = segments.iter().any(|s| s.gps_supported);
    Trip {
        id,
        start_time,
        end_time,
        segments,
        camera_kind,
        gps_supported,
        archive_only: false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::fs;

    #[test]
    fn probe_segment_sums_channel_file_sizes() {
        // Two scratch files with known sizes. mp4_probe will fail on
        // these (they're not real MP4s) and the channel records will
        // be empty defaults — that's fine; we're only asserting the
        // size aggregation path which runs independently of mp4_probe.
        let dir = temp_dir().join(format!(
            "tripviewer-probe-size-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("a.bin");
        let p2 = dir.join("b.bin");
        fs::write(&p1, vec![0u8; 1_024]).unwrap();
        fs::write(&p2, vec![0u8; 2_048]).unwrap();

        let probe = probe_segment(&[p1.clone(), p2.clone()], mp4_probe::probe);
        assert_eq!(probe.size_bytes, Some(3_072));

        // A path that doesn't exist is silently skipped — total only
        // reflects the files that stat'd successfully.
        let p_missing = dir.join("ghost.bin");
        let probe = probe_segment(&[p1.clone(), p_missing], mp4_probe::probe);
        assert_eq!(probe.size_bytes, Some(1_024));

        // All paths missing → size_bytes is None, not Some(0). The
        // distinction lets the UI render "—" instead of misleadingly
        // claiming the trip is zero bytes.
        let only_missing = dir.join("nope.bin");
        let probe = probe_segment(&[only_missing], mp4_probe::probe);
        assert!(probe.size_bytes.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    pub(crate) fn write_clip(path: &Path, media_conf: mp4::MediaConfig) {
        let config = mp4::Mp4Config {
            major_brand: "isom".parse().unwrap(),
            minor_version: 0,
            compatible_brands: vec![],
            timescale: 1000,
        };
        let file = fs::File::create(path).unwrap();
        let mut writer = mp4::Mp4Writer::write_start(file, &config).unwrap();
        let track = mp4::TrackConfig {
            track_type: mp4::TrackType::Video,
            timescale: 1000,
            language: "und".into(),
            media_conf,
        };
        writer.add_track(&track).unwrap();
        writer.write_end().unwrap();
    }

    pub(crate) fn h264(width: u16, height: u16) -> mp4::MediaConfig {
        mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
            width,
            height,
            seq_param_set: vec![0x67, 0x64, 0, 0x1f],
            pic_param_set: vec![0x68],
        })
    }

    #[test]
    fn camera_previews_are_not_clips() {
        let dir = tempfile::tempdir().unwrap();
        let hevc = mp4::MediaConfig::HevcConfig(mp4::HevcConfig { width: 640, height: 360 });
        let clip = |name: &str| dir.path().join(name);
        write_clip(&clip("NO20260103-120010-000001F_1.MP4"), h264(640, 360));
        write_clip(&clip("NO20260103-120010-000001F.MP4"), h264(1920, 1080));
        write_clip(&clip("NO20260103-120010-000001R_1.MP4"), hevc);
        // Another brand's clips can be this small.
        write_clip(&clip("2026_01_03_130010_00_F.MP4"), h264(640, 360));

        let scan = scan_folder_sync(dir.path(), dir.path()).unwrap();
        let segments = scan.trips.iter().flat_map(|t| &t.segments);
        let mut found: Vec<PathBuf> = segments
            .flat_map(|s| &s.channels)
            .map(|c| PathBuf::from(&c.file_path))
            .collect();
        found.sort();
        let kept = [
            "2026_01_03_130010_00_F.MP4",
            "NO20260103-120010-000001F.MP4",
            "NO20260103-120010-000001R_1.MP4",
        ];
        assert_eq!(found, kept.map(clip));
    }
}
