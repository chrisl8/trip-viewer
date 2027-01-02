//! The export itself, minus the Tauri glue: prepare the plan, write the
//! concat lists, render the mini-map, run ffmpeg, move the result into
//! place. Everything lives in a scratch directory that is removed on the
//! way out, success or not.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::error::AppError;
use crate::export::layout::{build_args, map_tile_size, ExportSpec, LayoutKind, MAP_FPS};
use crate::export::minimap::{render_frames, Backdrop, TrackPoint};
use crate::export::plan::{concat_list_text, prepare, MapStyle, Prepared, StartExportArgs};
use crate::export::runner::run_with_progress;
use crate::export::tiles::{choose_view, render_backdrop, HttpTiles, TileSource, TILE_URL};
use crate::gps;
use crate::metadata::mp4_probe;
use crate::timelapse::ffmpeg::{ffmpeg_command, tail_lines};
use crate::timelapse::CancelFlag;

#[derive(Debug)]
pub struct ExportOutcome {
    pub output_path: PathBuf,
    pub warnings: Vec<String>,
}

fn err(msg: impl Into<String>) -> AppError {
    AppError::Internal(msg.into())
}

/// Force an `.mp4` extension: the muxer is picked from it.
pub fn normalize_output_path(p: &str) -> PathBuf {
    let path = PathBuf::from(p);
    match path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("mp4") => path,
        _ => {
            let mut s = path.into_os_string();
            s.push(".mp4");
            PathBuf::from(s)
        }
    }
}

fn partial_path(output: &Path) -> PathBuf {
    let name = output
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export.mp4".into());
    output.with_file_name(format!(".{name}.partial.mp4"))
}

/// GPS points for the clip, in clip time. Points outside the clip (plus a
/// second of slack so the dot interpolates cleanly at the edges) are
/// dropped.
fn gather_track(args: &StartExportArgs, prepared: &Prepared) -> Vec<TrackPoint> {
    let mut pts: Vec<TrackPoint> = Vec::new();
    for src in &prepared.gps_sources {
        let points =
            gps::extract_for_kind(Path::new(&src.path), args.camera_kind).unwrap_or_default();
        for p in points {
            if !p.fix_ok || p.t_offset_s < 0.0 || p.t_offset_s > src.duration_s {
                continue;
            }
            let t = src.offset_s + p.t_offset_s;
            if t >= -1.0 && t <= prepared.duration_s + 1.0 {
                pts.push(TrackPoint {
                    t,
                    lat: p.lat,
                    lon: p.lon,
                });
            }
        }
    }
    pts.sort_by(|a, b| a.t.total_cmp(&b.t));
    pts
}

/// Street-map picture for the track, or why there isn't one.
fn build_backdrop(
    track: &[TrackPoint],
    w: u32,
    h: u32,
    source: &dyn TileSource,
) -> Result<Backdrop, String> {
    let latlon: Vec<(f64, f64)> = track.iter().map(|p| (p.lat, p.lon)).collect();
    let view = choose_view(&latlon, w, h).ok_or("no GPS points")?;
    let rgb = render_backdrop(&view, w, h, source)?;
    Ok(Backdrop { rgb, view })
}

/// True when `path` has an audio stream (or when that can't be told, so
/// the real run reports the problem). Run without an output file ffmpeg
/// only lists the streams and exits with an error, which is fine here.
fn has_audio_stream(ffmpeg_path: &str, path: &str) -> bool {
    let out = ffmpeg_command(ffmpeg_path)
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    let Ok(out) = out else {
        return true;
    };
    let text = String::from_utf8_lossy(&out.stderr);
    let mut streams = text
        .lines()
        .filter(|l| l.trim_start().starts_with("Stream #"))
        .peekable();
    streams.peek().is_none() || streams.any(|l| l.contains(" Audio:"))
}

/// Leave out the sound of channels whose recordings have no audio track
/// (the filter graph needs one), with a warning.
fn drop_channels_without_sound(prepared: &mut Prepared, ffmpeg_path: &str) {
    let mut kept = Vec::new();
    let mut warnings = Vec::new();
    for &(idx, vol) in &prepared.audio {
        if prepared.channel_files[idx]
            .iter()
            .all(|f| has_audio_stream(ffmpeg_path, f))
        {
            kept.push((idx, vol));
        } else {
            warnings.push(format!(
                "{} has no sound in this clip: its audio was left out",
                prepared.labels[idx]
            ));
        }
    }
    prepared.audio = kept;
    prepared.warnings.extend(warnings);
}

/// Draw the mini-map frames and store them as a small lossless video:
/// the raw frames would take hundreds of MB per hour of clip. They are
/// piped to a second ffmpeg, so they never exist uncompressed on disk.
fn render_map_video(
    ffmpeg_path: &str,
    track: &[TrackPoint],
    (w, h): (u32, u32),
    duration_s: f64,
    backdrop: Option<&Backdrop>,
    out: &Path,
) -> Result<(), AppError> {
    let mut child = ffmpeg_command(ffmpeg_path)
        .args(["-y", "-hide_banner", "-nostdin", "-loglevel", "error"])
        .args(["-f", "rawvideo", "-pixel_format", "rgb24", "-video_size"])
        .arg(format!("{w}x{h}"))
        .arg("-framerate")
        .arg(MAP_FPS.to_string())
        .args(["-i", "pipe:0", "-c:v", "ffv1", "-level", "3"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| err(format!("failed to spawn ffmpeg: {e}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| err("no pipe to ffmpeg for the mini-map"))?;
    // The writer (and with it ffmpeg's stdin) is closed when this block ends.
    let rendered = {
        let mut sink = BufWriter::new(stdin);
        render_frames(track, w, h, duration_s, backdrop, &mut sink).and_then(|n| {
            sink.flush()?;
            Ok(n)
        })
    };
    let done = child
        .wait_with_output()
        .map_err(|e| err(format!("error waiting on ffmpeg: {e}")))?;
    if !done.status.success() {
        return Err(err(format!(
            "could not encode the mini-map: {}",
            tail_lines(&String::from_utf8_lossy(&done.stderr), 4)
        )));
    }
    rendered.map_err(|e| err(format!("could not draw the mini-map: {e}")))?;
    Ok(())
}

/// ffmpeg doesn't reliably fail when a file in a concat list is missing: it
/// can stop that camera early and still report success.
fn check_recordings_exist(prepared: &Prepared) -> Result<(), AppError> {
    for file in prepared.channel_files.iter().flatten() {
        if !Path::new(file).is_file() {
            return Err(err(format!(
                "a recording in this part of the trip is missing: {file}"
            )));
        }
    }
    Ok(())
}

pub fn run_export(
    args: &StartExportArgs,
    ffmpeg_path: &str,
    cancel: &CancelFlag,
    tile_cache: Option<PathBuf>,
    on_progress: Arc<dyn Fn(f64) + Send + Sync>,
) -> Result<ExportOutcome, AppError> {
    let mut prepared = prepare(args)?;
    check_recordings_exist(&prepared)?;
    let output = normalize_output_path(&args.output_path);

    // Never write over a source recording.
    for seg in &args.segments {
        for f in &seg.files {
            if Path::new(&f.path) == output {
                return Err(err("the output file would overwrite a source recording"));
            }
        }
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let scratch = std::env::temp_dir().join(format!("tripviewer-export-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&scratch)?;
    let partial = partial_path(&output);

    let result = run_inner(
        args,
        &mut prepared,
        ffmpeg_path,
        cancel,
        on_progress,
        Work {
            scratch: &scratch,
            partial: &partial,
            tile_cache,
        },
    );
    let _ = fs::remove_dir_all(&scratch);

    match result {
        Ok(()) => match fs::rename(&partial, &output) {
            Ok(()) => Ok(ExportOutcome {
                output_path: output,
                warnings: prepared.warnings,
            }),
            Err(e) => {
                let _ = fs::remove_file(&partial);
                Err(err(format!("could not move the export into place: {e}")))
            }
        },
        Err(e) => {
            let _ = fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// Where one export keeps its files.
struct Work<'a> {
    /// Removed when the export ends.
    scratch: &'a Path,
    /// The hidden file ffmpeg writes before it is renamed into place.
    partial: &'a Path,
    /// Where downloaded map tiles are kept between exports.
    tile_cache: Option<PathBuf>,
}

fn run_inner(
    args: &StartExportArgs,
    prepared: &mut Prepared,
    ffmpeg_path: &str,
    cancel: &CancelFlag,
    on_progress: Arc<dyn Fn(f64) + Send + Sync>,
    work: Work<'_>,
) -> Result<(), AppError> {
    let Work {
        scratch,
        partial,
        tile_cache,
    } = work;
    drop_channels_without_sound(prepared, ffmpeg_path);

    let mut lists: Vec<PathBuf> = Vec::new();
    let mut gaps = Vec::new();
    for (i, files) in prepared.channel_files.iter().enumerate() {
        let fit = prepared.fit(i, |file| {
            mp4_probe::probe(Path::new(file)).ok().map(|m| m.duration_s)
        });
        let entries: Vec<(&str, f64, bool)> = files
            .iter()
            .zip(&prepared.gps_sources)
            .zip(&fit.too_long)
            .map(|((file, segment), &too_long)| (file.as_str(), segment.duration_s, too_long))
            .collect();
        let p = scratch.join(format!("channel{i}.txt"));
        fs::write(&p, concat_list_text(&entries))?;
        lists.push(p);
        let shown = i == prepared.main || prepared.slots.contains(&i);
        if shown && !fit.gaps.is_empty() {
            prepared.warnings.push(format!(
                "{} is missing in part of this clip, because its recording ends too early",
                prepared.labels[i]
            ));
        }
        gaps.push(fit.gaps);
    }

    // Mini-map: a small lossless 1 fps video that the main run reads.
    let mut map_video: Option<PathBuf> = None;
    if args.show_map && args.layout != LayoutKind::Surround {
        let track = gather_track(args, prepared);
        if track.is_empty() {
            prepared
                .warnings
                .push("Map skipped: no GPS data in this clip".into());
        } else {
            let (w, h) = map_tile_size(
                args.layout,
                args.slot_size,
                args.pip_edge,
                prepared.slots.len(),
            );
            let backdrop = if args.map_style == MapStyle::Streets {
                let mut tiles = HttpTiles::new(TILE_URL).with_cancel(cancel.clone());
                if let Some(dir) = tile_cache {
                    tiles = tiles.with_cache(dir);
                }
                match build_backdrop(&track, w, h, &tiles) {
                    Ok(b) => Some(b),
                    Err(_) if cancel.load(Ordering::Relaxed) => {
                        return Err(err("cancelled"));
                    }
                    Err(e) => {
                        prepared
                            .warnings
                            .push(format!("Street map unavailable ({e}): drew the route only"));
                        None
                    }
                }
            } else {
                None
            };
            let path = scratch.join("map.mkv");
            render_map_video(
                ffmpeg_path,
                &track,
                (w, h),
                prepared.duration_s,
                backdrop.as_ref(),
                &path,
            )?;
            map_video = Some(path);
        }
    }

    let mut spec = ExportSpec {
        layout: args.layout,
        slot_size: args.slot_size,
        pip_edge: args.pip_edge,
        quality: args.quality,
        codec: args.codec,
        trim_start_s: prepared.local_start_s,
        duration_s: prepared.duration_s,
        channel_lists: &lists,
        labels: &prepared.labels,
        main: prepared.main,
        slots: &prepared.slots,
        map: map_video.as_deref(),
        audio: &prepared.audio,
        delays_s: &prepared.delays_s,
        gaps: &gaps,
        from_start: &[],
        output: partial,
    };
    // A second more, because ffmpeg aims a bit early and pictures can be stored
    // out of order.
    let from_start: Vec<bool> = prepared
        .channel_files
        .iter()
        .enumerate()
        .map(|(i, files)| {
            let second = mp4_probe::second_keyframe_s(Path::new(&files[0])).unwrap_or(0.0);
            spec.seek_and_lead(i).0 < second + 1.0
        })
        .collect();
    spec.from_start = &from_start;
    let ff_args = build_args(&spec);

    let mut cmd = ffmpeg_command(ffmpeg_path);
    cmd.args(["-y", "-hide_banner", "-nostats", "-loglevel", "error"])
        .args(["-progress", "pipe:1"])
        .args(&ff_args);

    let cb = on_progress.clone();
    run_with_progress(cmd, prepared.duration_s, cancel, move |f| cb(f))?;
    on_progress(1.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_path_gets_an_mp4_extension() {
        assert_eq!(normalize_output_path("/a/b.mp4"), PathBuf::from("/a/b.mp4"));
        assert_eq!(normalize_output_path("/a/b.MP4"), PathBuf::from("/a/b.MP4"));
        assert_eq!(normalize_output_path("/a/b"), PathBuf::from("/a/b.mp4"));
        assert_eq!(
            normalize_output_path("/a/b.mov"),
            PathBuf::from("/a/b.mov.mp4")
        );
    }

    #[test]
    fn backdrop_failure_is_reported_not_fatal() {
        struct Down;
        impl TileSource for Down {
            fn fetch(&self, _: u32, _: u32, _: u32) -> Result<Vec<u8>, String> {
                Err("offline".into())
            }
        }
        let track = vec![TrackPoint {
            t: 0.0,
            lat: 45.0,
            lon: 12.0,
        }];
        assert_eq!(
            build_backdrop(&track, 384, 216, &Down).err().as_deref(),
            Some("offline")
        );
    }

    /// The ffmpeg on PATH, if any (the tests that need it are skipped
    /// without one). `TEST_FFMPEG` chooses another one, such as an old version.
    fn which_ffmpeg() -> Result<String, ()> {
        let ffmpeg = std::env::var("TEST_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
        let ok = ffmpeg_command(&ffmpeg)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            Ok(ffmpeg)
        } else {
            Err(())
        }
    }

    #[test]
    fn the_map_video_is_small_and_has_one_frame_per_second() {
        let Ok(ff) = which_ffmpeg() else {
            return; // no ffmpeg on this machine: nothing to check
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("map.mkv");
        let track: Vec<TrackPoint> = (0..60)
            .map(|i| TrackPoint {
                t: f64::from(i),
                lat: 45.0 + f64::from(i) * 1e-4,
                lon: 12.0 + f64::from(i) * 1e-4,
            })
            .collect();
        render_map_video(&ff, &track, (640, 360), 60.0, None, &out).unwrap();
        let size = fs::metadata(&out).unwrap().len();
        // 60 raw frames would be 41 MB.
        assert!(size < 2_000_000, "{size} bytes");
    }

    #[test]
    fn a_file_without_an_audio_track_is_detected() {
        let Ok(ff) = which_ffmpeg() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let silent = dir.path().join("silent.mp4");
        let with = dir.path().join("with.mp4");
        let run = |args: &[&str]| {
            ffmpeg_command(&ff)
                .args(["-y", "-v", "error"])
                .args(args)
                .status()
                .unwrap()
                .success()
        };
        assert!(run(&[
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=64x64:d=1",
            "-an",
            silent.to_str().unwrap()
        ]));
        assert!(run(&[
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=64x64:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1",
            "-shortest",
            with.to_str().unwrap()
        ]));
        assert!(!has_audio_stream(&ff, silent.to_str().unwrap()));
        assert!(has_audio_stream(&ff, with.to_str().unwrap()));
    }

    #[test]
    fn partial_file_is_hidden_next_to_the_output() {
        assert_eq!(
            partial_path(Path::new("/a/clip.mp4")),
            PathBuf::from("/a/.clip.mp4.partial.mp4")
        );
    }

    /// Exports two recordings of two cameras in one color at a time, and gives
    /// the color Rear has in the middle of each second. Front's clips last
    /// `front` seconds. Rear's first is red, and its second is green for 2 s
    /// and then blue.
    fn rear_colors(front: [f64; 2], rear_first: f64, start: f64, length: f64) -> Option<(String, Vec<String>)> {
        let ff = which_ffmpeg().ok()?;
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let make = |name: &str, parts: &[(&str, f64)]| {
            let source: String = parts
                .iter()
                .enumerate()
                .map(|(i, (color, s))| format!("color={color}:s=64x36:r=30:d={s}[c{i}];"))
                .collect();
            let ins: String = (0..parts.len()).map(|i| format!("[c{i}]")).collect();
            let graph = format!("{source}{ins}concat=n={}", parts.len());
            let done = ffmpeg_command(&ff)
                .args(["-y", "-v", "error", "-filter_complex", &graph])
                // With B-frames and a single keyframe, which is the hardest to
                // seek in.
                .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
                .arg(path(name))
                .status()
                .unwrap();
            assert!(done.success());
        };
        make("f1.mp4", &[("white", front[0])]);
        make("f2.mp4", &[("white", front[1])]);
        make("r1.mp4", &[("red", rear_first)]);
        make("r2.mp4", &[("lime", 2.0), ("blue", 2.0)]);
        let files = |n: u32| {
            serde_json::json!([
                {"label": "Front", "path": path(&format!("f{n}.mp4"))},
                {"label": "Rear", "path": path(&format!("r{n}.mp4"))}])
        };
        let json = serde_json::json!({
            "outputPath": path("out.mp4"), "cameraKind": "gm",
            "segments": [{"durationS": front[0], "files": files(1)},
                         {"durationS": front[1], "files": files(2)}],
            "startS": start, "durationS": length, "layout": "surround", "slotSize": "medium",
            "pipEdge": "top", "quality": "balanced", "mainLabel": "Front",
            "slotLabels": null, "showMap": false, "audio": []
        });
        let args: StartExportArgs = serde_json::from_value(json).unwrap();
        let done = run_export(&args, &ff, &CancelFlag::default(), None, Arc::new(|_| {})).unwrap();
        let colors = (0..length as u32)
            .map(|second| {
                let out = ffmpeg_command(&ff)
                    .args(["-v", "error", "-ss", &format!("{second}.5"), "-i"])
                    .arg(&done.output_path)
                    // Within Rear's place.
                    .args(["-vf", "crop=64:64:1000:780,scale=1:1", "-frames:v", "1"])
                    .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
                    .output()
                    .unwrap();
                let on: Vec<bool> = out.stdout.iter().map(|&v| v > 128).collect();
                match on[..] {
                    [false, false, false] => "black",
                    [true, false, false] => "red",
                    [false, true, false] => "green",
                    [false, false, true] => "blue",
                    _ => "?",
                }
                .to_string()
            })
            .collect();
        Some((done.warnings.join("\n"), colors))
    }

    #[test]
    fn a_camera_is_black_while_it_has_no_recording() {
        let Some((warnings, colors)) = rear_colors([4.0, 4.0], 2.0, 0.0, 8.0) else {
            return;
        };
        assert_eq!(colors, ["red", "red", "black", "black", "green", "green", "blue", "blue"]);
        assert!(warnings.starts_with("Rear "), "{warnings}");
    }

    #[test]
    fn a_camera_stays_in_step_if_the_clip_starts_where_it_has_no_recording() {
        let Some((_, colors)) = rear_colors([4.0, 4.0], 2.0, 3.0, 5.0) else {
            return;
        };
        assert_eq!(colors, ["black", "green", "green", "blue", "blue"]);
    }

    #[test]
    fn a_camera_that_ends_moments_before_the_others_keeps_its_picture() {
        let Some((warnings, colors)) = rear_colors([4.0, 4.0], 3.4, 0.0, 6.0) else {
            return;
        };
        assert_eq!(colors, ["red", "red", "red", "red", "green", "green"]);
        assert_eq!(warnings, "");
    }

    #[test]
    fn cameras_stay_in_step_after_front_ended_early() {
        // A trip is as long as its front recordings.
        let Some((_, colors)) = rear_colors([2.0, 4.0], 4.0, 0.0, 6.0) else {
            return;
        };
        assert_eq!(colors, ["red", "red", "green", "green", "blue", "blue"]);
    }

    #[test]
    fn the_first_recording_is_shown_wherever_the_clip_starts() {
        // ffmpeg before 9.1 left it out if the seek had to go back to its first
        // keyframe.
        for (start, colors) in [
            (0.0, &["red", "red", "red", "red", "green", "green", "blue"][..]),
            (0.04, &["red", "red", "red", "red", "green", "green", "blue"][..]),
            (2.0, &["red", "red", "green", "green", "blue"][..]),
        ] {
            let Some((_, shown)) = rear_colors([4.0, 4.0], 4.0, start, colors.len() as f64) else {
                return;
            };
            assert_eq!(shown, colors, "from {start} s");
        }
    }

    #[test]
    fn the_second_keyframe_is_found() {
        let Ok(ff) = which_ffmpeg() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        for (every, expected) in [("45", 1.5), ("1000", f64::INFINITY)] {
            let clip = dir.path().join(format!("{every}.mp4"));
            let done = ffmpeg_command(&ff)
                .args(["-v", "error", "-f", "lavfi", "-i", "color=red:s=64x36:r=30:d=4"])
                .args(["-c:v", "libx264", "-g", every])
                .arg(&clip)
                .status()
                .unwrap();
            assert!(done.success());
            assert_eq!(mp4_probe::second_keyframe_s(&clip), Some(expected));
        }
        assert_eq!(mp4_probe::second_keyframe_s(&dir.path().join("gone.mp4")), None);
    }

    /// Whether there is sound in the middle of each second. Front's first
    /// recording ends after 2 of its 4 seconds.
    fn sound(start: f64, length: u32) -> Option<Vec<bool>> {
        let ff = which_ffmpeg().ok()?;
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for (name, seconds) in [("1.mp4", 2), ("2.mp4", 4)] {
            let done = ffmpeg_command(&ff)
                .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("color=red:s=64x36:r=30:d={seconds}"))
                .args(["-f", "lavfi", "-i"])
                .arg(format!("sine=d={seconds}"))
                .args(["-c:v", "libx264", "-bf", "0"])
                .arg(path(name))
                .status()
                .unwrap();
            assert!(done.success());
        }
        let segment = |n: u32| {
            serde_json::json!({"durationS": 4.0, "files": [
                {"label": "Front", "path": path(&format!("{n}.mp4"))}]})
        };
        let json = serde_json::json!({
            "outputPath": path("out.mp4"), "cameraKind": "wolfBox",
            "segments": [segment(1), segment(2)],
            "startS": start, "durationS": length, "layout": "side", "slotSize": "medium",
            "pipEdge": "top", "quality": "balanced", "mainLabel": "Front",
            "slotLabels": null, "showMap": false, "audio": [{"label": "Front", "volume": 1.0}]
        });
        let args: StartExportArgs = serde_json::from_value(json).unwrap();
        let done = run_export(&args, &ff, &CancelFlag::default(), None, Arc::new(|_| {})).unwrap();
        let heard = |second: u32| {
            let out = ffmpeg_command(&ff)
                .args(["-v", "error", "-i"])
                .arg(&done.output_path)
                .args(["-ss", &format!("{second}.4"), "-t", "0.2", "-f", "s16le", "-ac", "1", "-"])
                .output()
                .unwrap();
            let samples = out.stdout.as_chunks::<2>().0;
            samples.iter().any(|&s| i16::from_le_bytes(s).abs() > 500)
        };
        Some((0..length).map(heard).collect())
    }

    #[test]
    fn a_missing_part_is_silent_and_later_sound_stays_in_place() {
        let Some(all) = sound(0.0, 8) else {
            return;
        };
        assert_eq!(all, [true, true, false, false, true, true, true, true]);
        assert_eq!(sound(3.0, 3).unwrap(), [false, true, true]);
    }

    #[test]
    fn a_missing_recording_is_reported_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out").join("clip.mp4");
        let json = serde_json::json!({
            "outputPath": out, "cameraKind": "wolfBox",
            "segments": [{"durationS": 60.0, "files": [
                {"label": "Front", "path": dir.path().join("gone_F.MP4")}]}],
            "startS": 0, "durationS": 10, "layout": "side", "slotSize": "medium",
            "pipEdge": "top", "quality": "balanced", "mainLabel": "Front",
            "slotLabels": null, "showMap": false, "audio": []
        });
        let args: StartExportArgs = serde_json::from_value(json).unwrap();
        let cancel = CancelFlag::default();
        let e = run_export(&args, "ffmpeg", &cancel, None, Arc::new(|_| {})).unwrap_err();
        assert!(e.to_string().contains("gone_F.MP4"), "{e}");
        assert!(!out.parent().unwrap().exists());
    }
}
