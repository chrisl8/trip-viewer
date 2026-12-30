//! Thin wrapper around `std::process::Command` for the ffmpeg binary.
//!
//! Two entry points:
//! - `probe_ffmpeg(path)` verifies the binary runs and reports whether
//!   `hevc_nvenc` is available. Called by the Test button in the
//!   settings dialog.
//! - `encode_trip_channel(...)` invokes ffmpeg with each segment as a
//!   separate `-i` input fed through the concat *filter* (not the
//!   concat demuxer), polling the cancel flag while the child runs.
//!   On cancel, the child is killed and the partial output deleted.
//!   The concat filter is load-bearing on the CUDA path: NVDEC +
//!   scale_cuda + concat *demuxer* fails reliably with
//!   "Error reinitializing filters! ... -40 (Function not implemented)"
//!   when the segment changes mid-stream, even when the inputs are
//!   parameter-uniform. The concat filter normalizes streams across
//!   inputs in the filter graph and survives the same boundaries.
//!
//! Missing sibling channels are no longer plugged with black-frame
//! placeholders — a channel that's off for part of a trip is encoded
//! from its real footage only, and the player holds + black-overlays it
//! across the gaps (see `speed_curve::restrict_curve_to_coverage`).

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::error::AppError;
use crate::export::runner::parse_progress_line;
use crate::metadata::mp4_probe::{self, KeyframeSpacing};
use crate::timelapse::gpu_gate::{GpuGate, RunError};
use crate::timelapse::speed_curve::{self, CurveSegment};
use crate::timelapse::types::{Channel, FfmpegCapabilities, Tier};
use crate::timelapse::CancelFlag;

// On Windows, a GUI-subsystem process (the installed build sets
// `windows_subsystem = "windows"`) that spawns a console child via
// `Command::new` gets a fresh console window unless `CREATE_NO_WINDOW`
// is set on the creation flags. Route every ffmpeg invocation in the
// crate through this helper so the installed build runs silently.
#[cfg(windows)]
pub(crate) fn ffmpeg_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(not(windows))]
pub(crate) fn ffmpeg_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    Command::new(program)
}

/// macOS only: returns true if the file at `path` has the
/// `com.apple.quarantine` extended attribute. Files downloaded from
/// the internet (Safari, browser, AirDrop) get this attribute set;
/// Gatekeeper then refuses to run unsigned/un-notarized binaries that
/// carry it. `xattr -p` exits 0 when the attribute is present, non-zero
/// when it's not. Any other failure (file missing, xattr binary missing
/// on a stripped system) is treated as "not quarantined" so the caller
/// surfaces the underlying probe error rather than a misleading
/// quarantine prompt.
#[cfg(target_os = "macos")]
pub fn has_quarantine_attr(path: &str) -> bool {
    Command::new("xattr")
        .arg("-p")
        .arg("com.apple.quarantine")
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// macOS only: strips `com.apple.quarantine` from `path`. Treats
/// "already absent" as success so retries are idempotent.
#[cfg(target_os = "macos")]
pub fn clear_quarantine_attr(path: &str) -> Result<(), AppError> {
    let output = Command::new("xattr")
        .arg("-d")
        .arg("com.apple.quarantine")
        .arg(path)
        .output()
        .map_err(|e| AppError::Internal(format!("could not run xattr: {e}")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("No such xattr") {
        return Ok(());
    }
    Err(AppError::Internal(format!(
        "xattr -d failed: {}",
        stderr.trim()
    )))
}

/// Run `ffmpeg -version` and `ffmpeg -encoders`, returning the parsed
/// capabilities. Returns an error if the binary can't be executed or
/// doesn't produce recognizable ffmpeg output.
pub fn probe_ffmpeg(path: &str) -> Result<FfmpegCapabilities, AppError> {
    let version_out = ffmpeg_command(path)
        .arg("-version")
        .output()
        .map_err(|e| AppError::Internal(format!("could not run ffmpeg at {path}: {e}")))?;
    if !version_out.status.success() {
        return Err(AppError::Internal(format!(
            "ffmpeg -version exited with status {}",
            version_out.status
        )));
    }
    let stdout = String::from_utf8_lossy(&version_out.stdout);
    let version_line = stdout
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if !version_line.starts_with("ffmpeg") {
        return Err(AppError::Internal(format!(
            "expected 'ffmpeg version ...' but got: {version_line}"
        )));
    }

    // `-encoders` lists everything compiled in; look for hevc_nvenc.
    let encoders_out = ffmpeg_command(path)
        .arg("-hide_banner")
        .arg("-encoders")
        .output()
        .map_err(|e| AppError::Internal(format!("could not list ffmpeg encoders: {e}")))?;
    let encoders_text = String::from_utf8_lossy(&encoders_out.stdout);
    if !encoders_out.status.success() {
        return Err(AppError::Internal(
            "ffmpeg could not list its encoders".into(),
        ));
    }
    // Adapt the full fork's finite encode/decode/scale probe, keeping the
    // existing upstream capability shape and CPU fallback. A compiled NVENC
    // entry is not evidence that a usable NVIDIA device is installed.
    let scale_cuda = has_filter(path, "scale_cuda");
    let nvenc_hevc = if encoders_text.contains("hevc_nvenc") {
        nvenc_usable(path, scale_cuda)
    } else {
        false
    };
    if !nvenc_hevc && !encoders_text.contains("libx265") {
        return Err(AppError::Internal(
            "no usable HEVC encoder: NVENC unavailable and libx265 absent".into(),
        ));
    }

    let additional_encoder = if nvenc_hevc {
        None
    } else {
        probe_additional_encoder(path, &encoders_text)
    };

    Ok(FfmpegCapabilities {
        hardware_encoder: additional_encoder.map(|encoder| encoder.as_str().to_string()),
        additional_encoder,
        version: version_line,
        nvenc_hevc,
        scale_cuda,
    })
}

pub(crate) fn probe_additional_encoder(path: &str, listing: &str) -> Option<Encoder> {
    let listed = |encoder: Encoder| listing.lines().any(|line| {
        line.split_whitespace().nth(1) == Some(encoder.as_str())
    });
    let candidates: Vec<Encoder> = if cfg!(target_os = "linux") {
        let mut nodes: Vec<_> = fs::read_dir("/sys/class/drm").into_iter().flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let node = entry.file_name().to_str()?.strip_prefix("renderD")?.parse().ok()?;
                let vendor = fs::read_to_string(entry.path().join("device/vendor")).ok()?;
                matches!(vendor.trim(), "0x8086" | "0x1002").then_some(node)
            }).collect();
        nodes.sort_unstable();
        nodes.into_iter().map(|node| Encoder::HevcVaapi { node }).collect()
    } else if cfg!(windows) {
        vec![Encoder::HevcAmf, Encoder::HevcQsv]
    } else {
        Vec::new()
    };
    candidates.into_iter().filter(|encoder| listed(*encoder))
        .find(|&encoder| verify_additional_encoder(path, encoder))
}

fn verify_additional_encoder(path: &str, encoder: Encoder) -> bool {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut cmd = ffmpeg_command(path);
    apply_loglevel_flags(&mut cmd);
    apply_input_flags(&mut cmd, encoder, false);
    let filter = speed_curve::compose_window_filter("scale", 8);
    cmd.args(["-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=30:duration=1",
        "-filter_complex", &encoder.output_filter(filter), "-map", "[out]", "-an"]);
    apply_encoder_flags(&mut cmd, encoder, Some(1));
    cmd.args(["-f", "null", "-"]);
    run_ffmpeg_with_deadline(&mut cmd, &cancel, Some(Duration::from_secs(10))).is_ok()
}

fn has_filter(path: &str, name: &str) -> bool {
    ffmpeg_command(path)
        .args(["-hide_banner", "-filters"])
        .output()
        .is_ok_and(|o| lists_filter(&String::from_utf8_lossy(&o.stdout), name))
}

/// `-filters` prints ` .. scale_cuda  V->V  description` lines.
fn lists_filter(listing: &str, name: &str) -> bool {
    listing
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// One failed test encode shouldn't move a whole batch to the CPU, so a
/// failure is tried again. A GPU that is merely out of memory counts as
/// usable: `GpuGate` makes the encodes wait until there is room.
fn nvenc_usable(path: &str, scale_cuda: bool) -> bool {
    for attempt in 1..=2 {
        if attempt > 1 {
            thread::sleep(Duration::from_secs(1));
        }
        match verify_nvenc_pipeline(path, scale_cuda) {
            Ok(()) => return true,
            Err(error) if error.is_gpu_busy() => {
                eprintln!("[timelapse] NVENC test ran out of GPU memory; encodes will wait");
                return true;
            }
            Err(error) => eprintln!(
                "[timelapse] NVENC test failed (attempt {attempt}/2): {}",
                AppError::from(error)
            ),
        }
    }
    false
}

fn verify_nvenc_pipeline(path: &str, scale_cuda: bool) -> Result<(), RunError> {
    let encoder = Encoder::HevcNvenc { scale_cuda };
    struct ProbeFile(PathBuf);
    impl Drop for ProbeFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let source = ProbeFile(std::env::temp_dir().join(format!(
        "tripviewer-nvenc-probe-{}.mp4",
        uuid::Uuid::new_v4()
    )));
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut encode = ffmpeg_command(path);
    apply_loglevel_flags(&mut encode);
    encode.args([
        "-f",
        "lavfi",
        "-i",
        "color=size=1920x1080:rate=30:duration=1",
        "-an",
        "-vf",
        "format=nv12",
    ]);
    apply_encoder_flags(&mut encode, encoder, Some(1));
    encode.arg(&source.0);
    run_ffmpeg_with_deadline(&mut encode, &cancel, Some(Duration::from_secs(10)))?;
    let mut pipeline = ffmpeg_command(path);
    apply_loglevel_flags(&mut pipeline);
    apply_input_flags(&mut pipeline, encoder, false);
    pipeline.args(["-stream_loop", "7", "-i"]);
    pipeline
        .arg(&source.0)
        .arg("-filter_complex")
        .arg(speed_curve::compose_window_filter(encoder.scale_filter(false), 8))
        .args(["-map", "[out]", "-an"]);
    apply_encoder_flags(&mut pipeline, encoder, Some(1));
    pipeline.args(["-f", "null", "-"]);
    run_ffmpeg_with_deadline(&mut pipeline, &cancel, Some(Duration::from_secs(10)))
}

/// What encoder the caller picked for this invocation. Decided once at
/// job-start time from the cached capabilities so a whole batch uses a
/// consistent codec.
#[derive(Debug, Clone, Copy)]
pub enum Encoder {
    HevcNvenc {
        /// ffmpeg can also resize on the GPU. Some builds with NVENC can't,
        /// such as the one in the Flatpak runtime. Resizing on the CPU
        /// between GPU decode and encode was just as fast (4K, RTX 3080 Ti).
        scale_cuda: bool,
    },
    HevcAmf,
    HevcQsv,
    HevcVaapi { node: u32 },
    LibX265,
}

impl Encoder {
    pub fn as_str(&self) -> &'static str {
        match self {
            Encoder::HevcNvenc { .. } => "hevc_nvenc",
            Encoder::HevcAmf => "hevc_amf",
            Encoder::HevcQsv => "hevc_qsv",
            Encoder::HevcVaapi { .. } => "hevc_vaapi",
            Encoder::LibX265 => "libx265",
        }
    }

    /// The filter that resizes frames. `scale_cuda` keeps them on the GPU
    /// from decode to encode.
    pub fn scale_filter(&self, software_input: bool) -> &'static str {
        match self {
            Encoder::HevcNvenc { scale_cuda: true } if !software_input => "scale_cuda",
            _ => "scale",
        }
    }

    pub fn uses_nvenc(&self) -> bool {
        matches!(self, Encoder::HevcNvenc { .. })
    }

    pub fn has_cpu_retry(self) -> bool {
        matches!(self, Encoder::HevcAmf | Encoder::HevcQsv | Encoder::HevcVaapi { .. })
    }

    fn output_filter(self, filter: String) -> String {
        if matches!(self, Encoder::HevcVaapi { .. }) {
            // Upload only the final CPU-scaled frames for VA-API encoding.
            filter.replace("[out]", ",format=nv12,hwupload[out]")
        } else {
            filter
        }
    }

    pub fn pick(caps: &FfmpegCapabilities) -> Self {
        if caps.nvenc_hevc {
            Encoder::HevcNvenc { scale_cuda: caps.scale_cuda }
        } else {
            caps.additional_encoder.unwrap_or(Encoder::LibX265)
        }
    }
}

/// Arguments for one per-channel encode. `source_paths` are the
/// ordered segment files for this trip+channel. `output_path` is the
/// final .mp4 location; the function overwrites anything already there.
///
/// `windows` + `total_duration_s` feed `speed_curve::compose_filter`
/// to produce the `filter_complex` body. For fixed tiers this is a
/// one-stage passthrough; for variable tiers it's the alternating
/// base/event-rate concat. The three channels of a given trip-tier
/// share identical `(windows, total_duration_s)` so they stay synced.
pub struct EncodeArgs<'a> {
    pub ffmpeg_path: &'a str,
    pub source_paths: &'a [String],
    pub output_path: &'a Path,
    #[allow(dead_code)] // surfaced via EncodeArgs for future logging/metrics
    pub tier: Tier,
    #[allow(dead_code)] // referenced by future log lines and metrics
    pub channel: Channel,
    pub encoder: Encoder,
    /// Pre-built speed curve. The dispatcher in `encode_trip_channel`
    /// reads `curve.len()` to choose between the single-shot filter
    /// graph (1 segment) and the multi-window pipeline (2+ segments).
    /// Worker builds the curve once per job and reuses it for the
    /// persisted JSON metadata, so we accept it as input rather than
    /// rebuilding from `(windows, tier, total_duration)`.
    pub curve: &'a [CurveSegment],
    /// Per-job scratch directory for temp files. The multi-window
    /// path writes a stream-copied source MP4 and one MP4 per curve
    /// segment here, then deletes them on success or failure. Caller
    /// guarantees the directory exists and sweeps any leftover files
    /// after `encode_trip_channel` returns.
    pub scratch_dir: &'a Path,
    /// Cap on the per-encode CPU thread pool. Honored only by the
    /// `LibX265` path (NVENC's encode threads are GPU-side). Used when
    /// the worker runs N parallel ffmpegs to keep the combined x265
    /// thread count near the host's logical-core count instead of N×
    /// oversubscribing it. `None` = let x265 pick its own pool size.
    pub cpu_pool_threads: Option<usize>,
    /// Force software decode + `scale` (CPU) filter even when `encoder`
    /// is `HevcNvenc`. NVENC encoding stays GPU-side. Caller sets this
    /// for jobs whose concat source mixes black-placeholder segments
    /// with real Wolf Box footage: NVDEC + the auto-inserted `scale_cuda`
    /// scaler can't reinit when stream parameters shift at the
    /// placeholder→real boundary (SAR, tbn, even sub-bitstream HEVC SPS
    /// differences trip it), surfacing as `auto_scaler reinit -38
    /// ENOSYS`. Software decode tolerates the boundary cleanly. Per-job
    /// flag rather than a global setting so the common (no-pad) case
    /// keeps the fast end-to-end CUDA path.
    pub software_input: bool,
    /// Holds GPU encodes back while VRAM is short. Unused on the CPU path.
    pub gpu_gate: &'a GpuGate<'a>,
    /// Told how much of this encode is finished, from 0 to 1.
    pub progress: &'a OnProgress<'a>,
}

pub type OnProgress<'a> = dyn Fn(f64) + Sync + 'a;

/// How long the finished video plays, in seconds.
fn output_length(curve: &[CurveSegment]) -> f64 {
    curve.iter().map(|s| (s.concat_end - s.concat_start).max(0.0) / f64::from(s.rate.max(1))).sum()
}

/// Encode one (trip, tier, channel) output. Blocks until the encode
/// completes, polling `cancel` every 500ms; if cancelled, kills any
/// in-flight ffmpeg child and deletes partial output before returning.
/// Returns `Ok(output_path)` on success.
///
/// Dispatches between two pipelines based on curve length:
/// - **Single segment** (fixed tiers, or variable tiers with no event
///   windows): one ffmpeg invocation feeding all source segments
///   through a `concat → scale → setpts` graph. Memory bounded by the
///   decoder's own queues (~2 GB).
/// - **Multi segment** (variable tiers with event windows): split into
///   three phases — stream-copy the sources into a temp single MP4,
///   encode each curve segment from that source as its own small
///   ffmpeg, then stream-copy the per-window outputs into the final
///   file. The per-process memory profile is bounded by a single-
///   stream pipeline regardless of how many windows the curve has —
///   the previous `split=N → trim → concat=N` graph buffered frames
///   on inactive concat inputs and pinned 12–36 GB per job.
pub fn encode_trip_channel(
    args: &EncodeArgs<'_>,
    cancel: &CancelFlag,
) -> Result<PathBuf, AppError> {
    if args.source_paths.is_empty() {
        return Err(AppError::Internal("no source segments for trip".into()));
    }

    if let Some(parent) = args.output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(args.scratch_dir)
        .map_err(|e| AppError::Internal(format!("scratch dir create failed: {e}")))?;

    // Encode to a temp file inside the per-job scratch dir, then
    // atomically rename onto `output_path` on success. This way a
    // failed re-encode (corrupt source, ffmpeg crash, missing sibling,
    // cancel) never destroys the previous good output — the user
    // keeps the working timelapse until a replacement is ready. Both
    // paths live under `<archive>/Timelapses/` (scratch is the `.tmp/`
    // subtree), so the rename is in-filesystem and atomic.
    let tmp_output = args.scratch_dir.join("__output.mp4");
    if tmp_output.exists() {
        let _ = fs::remove_file(&tmp_output);
    }

    let tmp_args = EncodeArgs {
        ffmpeg_path: args.ffmpeg_path,
        source_paths: args.source_paths,
        output_path: &tmp_output,
        tier: args.tier,
        channel: args.channel,
        encoder: args.encoder,
        curve: args.curve,
        scratch_dir: args.scratch_dir,
        cpu_pool_threads: args.cpu_pool_threads,
        software_input: args.software_input,
        gpu_gate: args.gpu_gate,
        progress: args.progress,
    };

    let encode_result = if args.curve.len() <= 1 {
        encode_single_shot(&tmp_args, cancel)
    } else {
        encode_multi_window(&tmp_args, cancel)
    };

    match encode_result {
        Ok(_) => match fs::rename(&tmp_output, args.output_path) {
            Ok(()) => Ok(args.output_path.to_path_buf()),
            Err(e) => {
                let _ = fs::remove_file(&tmp_output);
                Err(AppError::Internal(format!(
                    "could not move encoded output into place: {e}"
                )))
            }
        },
        Err(e) => {
            let _ = fs::remove_file(&tmp_output);
            Err(e)
        }
    }
}

/// Encode several timelapses of the same channel while decoding it only
/// once. Decoding is the slowest step on a GPU: 8x and 16x together took
/// 13.8 s where 8x alone took 13.3 s (3 minutes of 4K, RTX 3080 Ti).
///
/// All `outputs` must have the same sources. Nothing is put in place until
/// every encode has succeeded, so on failure the caller can still encode
/// them one by one. `progress` covers all of them together.
pub fn encode_shared(
    outputs: &[EncodeArgs<'_>],
    cancel: &CancelFlag,
    progress: &OnProgress<'_>,
) -> Result<(), AppError> {
    // Windows allows about 32,000 characters for a whole command line.
    const MAX_FILTER_LEN: usize = 20_000;

    let Some(first) = outputs.first() else {
        return Ok(());
    };
    if first.source_paths.is_empty() {
        return Err(AppError::Internal("no source segments for trip".into()));
    }
    let curves: Vec<&[CurveSegment]> = outputs.iter().map(|o| o.curve).collect();
    let scale_filter = first.encoder.scale_filter(first.software_input);
    let filter = speed_curve::compose_shared_filter(scale_filter, &curves);
    if filter.len() > MAX_FILTER_LEN {
        return Err(AppError::Internal("too many events for one command".into()));
    }
    for o in outputs {
        fs::create_dir_all(o.scratch_dir)?;
        if let Some(parent) = o.output_path.parent() {
            fs::create_dir_all(parent)?;
        }
    }

    let source_path = first.scratch_dir.join("__shared_source.mp4");
    let temp_paths: Vec<PathBuf> = outputs
        .iter()
        .map(|o| o.scratch_dir.join("__shared_output.mp4"))
        .collect();
    let result = prepare_concat_source(first.source_paths, &source_path, first.ffmpeg_path, cancel)
        .and_then(|()| {
            let mut cmd = ffmpeg_command(first.ffmpeg_path);
            apply_loglevel_flags(&mut cmd);
            apply_input_flags(&mut cmd, first.encoder, first.software_input);
            cmd.arg("-i").arg(&source_path).arg("-filter_complex").arg(&filter);
            for (i, (o, temp)) in outputs.iter().zip(&temp_paths).enumerate() {
                cmd.arg("-map").arg(format!("[out{i}]")).arg("-an");
                apply_encoder_flags(&mut cmd, o.encoder, o.cpu_pool_threads);
                cmd.arg(temp);
            }
            // With several outputs, ffmpeg reports the one that is furthest.
            let length = curves.iter().map(|c| output_length(c)).fold(0.0, f64::max);
            run_encode(cmd, first.encoder, first.gpu_gate, cancel, length, progress)
        })
        .and_then(|()| {
            for (o, temp) in outputs.iter().zip(&temp_paths) {
                fs::rename(temp, o.output_path).map_err(|e| {
                    AppError::Internal(format!("could not move encoded output into place: {e}"))
                })?;
            }
            Ok(())
        });
    let _ = fs::remove_file(&source_path);
    for temp in &temp_paths {
        let _ = fs::remove_file(temp);
    }
    result
}

/// Two-phase pipeline for single-segment curves: stream-copy the
/// input segments into a single MP4 via the concat demuxer, then
/// encode that single source with a one-input filter graph. This
/// replaces the older "N `-i` inputs through a `concat` filter"
/// approach, which allocated a separate NVDEC context per input —
/// observed ~200 MB of host RAM per `-hwaccel cuda` input, scaling
/// linearly with segment count and pushing a 200-segment trip to
/// 40 GB resident.
///
/// With one prepared source there's exactly one decoder context
/// regardless of how many segments the trip has. Stream-copy concat
/// also means phase 1 doesn't decode at all, so memory there is
/// trivial.
fn encode_single_shot(args: &EncodeArgs<'_>, cancel: &CancelFlag) -> Result<PathBuf, AppError> {
    fs::create_dir_all(args.scratch_dir)
        .map_err(|e| AppError::Internal(format!("scratch dir create failed: {e}")))?;

    // Phase 1: source prep. Concat-demuxer + `-c copy` produces a
    // single MP4 holding every input segment back-to-back, with no
    // re-encode. Wolf Box recordings + matched-parameter black
    // placeholders share codec/resolution/fps/pix_fmt by construction,
    // so the demuxer accepts them without normalization.
    let source_path = args.scratch_dir.join("__single_source.mp4");
    if let Err(e) = prepare_concat_source(args.source_paths, &source_path, args.ffmpeg_path, cancel)
    {
        if source_path.exists() {
            let _ = fs::remove_file(&source_path);
        }
        return Err(e);
    }

    // Phase 2: one ffmpeg, one input, one decoder context. Filter
    // is the same simple `scale + setpts` shape used for per-window
    // encodes in the multi-window path; the single-segment curve's
    // rate determines the speed factor.
    let rate = args.curve.first().map(|s| s.rate).unwrap_or(1);
    let scale_filter = args.encoder.scale_filter(args.software_input);
    let filter = args.encoder.output_filter(speed_curve::compose_window_filter(scale_filter, rate));

    let mut cmd = ffmpeg_command(args.ffmpeg_path);
    apply_loglevel_flags(&mut cmd);

    apply_input_flags(&mut cmd, args.encoder, args.software_input);
    let span_s = args.curve.first().map_or(0.0, |s| s.concat_end - s.concat_start);
    if keyframes_suffice(mp4_probe::keyframe_spacing(&source_path), rate, span_s) {
        apply_keyframes_only(&mut cmd);
    }

    cmd.arg("-i")
        .arg(&source_path)
        .arg("-filter_complex")
        .arg(&filter)
        .arg("-map")
        .arg("[out]")
        .arg("-an");

    apply_encoder_flags(&mut cmd, args.encoder, args.cpu_pool_threads);

    cmd.arg(args.output_path);

    let length = output_length(args.curve);
    let result = run_encode(cmd, args.encoder, args.gpu_gate, cancel, length, args.progress);
    let _ = fs::remove_file(&source_path);

    match result {
        Ok(()) => Ok(args.output_path.to_path_buf()),
        Err(e) => {
            if args.output_path.exists() {
                let _ = fs::remove_file(args.output_path);
            }
            Err(e)
        }
    }
}

/// Three-phase pipeline that fans the per-window encodes out into
/// independent ffmpeg invocations instead of a single big filter
/// graph. Trades a few extra spawns for a per-process memory profile
/// that's bounded by a single decoder pipeline (~1–2 GB) instead of
/// the `split=N` fan-out's `~N × frame_buffer` cost.
fn encode_multi_window(args: &EncodeArgs<'_>, cancel: &CancelFlag) -> Result<PathBuf, AppError> {
    fs::create_dir_all(args.scratch_dir).map_err(|e| {
        AppError::Internal(format!("scratch dir create failed: {e}"))
    })?;

    let source_path = args.scratch_dir.join("__multi_source.mp4");
    let prep_result = prepare_concat_source(
        args.source_paths,
        &source_path,
        args.ffmpeg_path,
        cancel,
    );
    if let Err(e) = prep_result {
        if source_path.exists() {
            let _ = fs::remove_file(&source_path);
        }
        return Err(e);
    }

    // Probe the prepared source's real duration. The curve is derived
    // from front-segment durations; if a channel's real footage is even
    // slightly shorter (clock skew, or a stub sibling that slipped past
    // the coverage check), a tail window could seek at/after EOF, decode
    // zero frames, and the CUDA filter never inits → NVENC fails to open
    // ("hw_frames_ctx must be set" / -22). Clamp every window's seek+len
    // to the real source so that can never happen. Probe failure → no
    // clamp (treat as unbounded; preserves prior behavior).
    let source_dur = crate::metadata::mp4_probe::probe(&source_path)
        .map(|m| m.duration_s)
        .unwrap_or(f64::INFINITY);
    let spacing = mp4_probe::keyframe_spacing(&source_path);

    // Phase 2: per-window encode. Each ffmpeg consumes the prepared
    // source with a fast input seek, scales, applies the segment's
    // rate, and writes a small MP4. Sequential within the job so we
    // don't undo the memory savings by running them in parallel.
    // Each path comes with how long it should play.
    let mut window_paths: Vec<(PathBuf, f64)> = Vec::with_capacity(args.curve.len());
    let mut window_err: Option<AppError> = None;
    let total_length = output_length(args.curve);
    let mut finished_length = 0.0;
    for (i, seg) in args.curve.iter().enumerate() {
        let mut duration = (seg.concat_end - seg.concat_start).max(0.0);
        // Skip a window that starts at/after the real source end, and
        // truncate one that straddles it — either way no zero-frame seek.
        if seg.concat_start >= source_dur {
            eprintln!(
                "[timelapse] skipping window {i} at {:.3}s — past source end {:.3}s",
                seg.concat_start, source_dur
            );
            continue;
        }
        if seg.concat_start + duration > source_dur {
            duration = source_dur - seg.concat_start;
        }
        if duration <= 0.0 {
            // build_curve drops zero-width segments today, but if a
            // future change leaks one through, skipping it here keeps
            // the pipeline robust rather than failing the whole job.
            continue;
        }
        let window_path = args.scratch_dir.join(format!("__multi_window_{i}.mp4"));
        let window_length = duration / f64::from(seg.rate);
        let on_window = |fraction: f64| {
            (args.progress)((finished_length + fraction * window_length) / total_length);
        };
        match encode_window(
            &source_path,
            seg.concat_start,
            duration,
            seg.rate,
            keyframes_suffice(spacing, seg.rate, duration),
            args.encoder,
            args.software_input,
            &window_path,
            args.ffmpeg_path,
            args.cpu_pool_threads,
            args.gpu_gate,
            cancel,
            &on_window,
        ) {
            Ok(()) => {
                finished_length += window_length;
                window_paths.push((window_path, window_length));
            }
            Err(e) => {
                window_err = Some(e);
                break;
            }
        }
    }

    // Source MP4 is no longer needed once the per-window encodes have
    // finished (or aborted). Free the disk regardless of outcome.
    let _ = fs::remove_file(&source_path);

    if let Some(e) = window_err {
        for (w, _) in &window_paths {
            let _ = fs::remove_file(w);
        }
        return Err(e);
    }

    if window_paths.is_empty() {
        return Err(AppError::Internal(
            "multi-window encode produced no segments — curve had no usable spans".into(),
        ));
    }

    // Phase 3: stream-copy concat the per-window outputs into the
    // final file. No re-encode, no decode — purely muxing.
    let result = concat_window_outputs(
        &window_paths,
        args.output_path,
        args.ffmpeg_path,
        cancel,
    );
    for (w, _) in &window_paths {
        let _ = fs::remove_file(w);
    }
    match result {
        Ok(()) => Ok(args.output_path.to_path_buf()),
        Err(e) => {
            if args.output_path.exists() {
                let _ = fs::remove_file(args.output_path);
            }
            Err(e)
        }
    }
}

/// Phase 1 of the multi-window pipeline: stream-copy the input
/// segments into a single MP4 via the concat demuxer. No re-encode
/// — ffmpeg runs in pure mux mode so memory and CPU are trivial.
/// Output is the same total bitrate as the inputs combined.
fn prepare_concat_source(
    sources: &[String],
    output: &Path,
    ffmpeg_path: &str,
    cancel: &CancelFlag,
) -> Result<(), AppError> {
    let parent = output.parent().ok_or_else(|| {
        AppError::Internal("multi-window source output has no parent dir".into())
    })?;
    let list_path = parent.join("__multi_source_list.txt");
    write_concat_list(sources, &list_path)?;

    let mut cmd = ffmpeg_command(ffmpeg_path);
    apply_loglevel_flags(&mut cmd);
    cmd.arg("-f")
        .arg("concat")
        .arg("-safe")
        .arg("0")
        .arg("-i")
        .arg(&list_path)
        .arg("-c")
        .arg("copy")
        .arg("-an")
        .arg(output);

    let result = run_ffmpeg_with_cancel(&mut cmd, cancel);
    let _ = fs::remove_file(&list_path);
    Ok(result?)
}

/// Phase 2 of the multi-window pipeline: encode one curve segment as
/// its own MP4. Single input (the prepared source), single-stream
/// filter graph (`scale + setpts`), one ffmpeg per call. Uses keyframe-
/// aligned input seek (`-ss` before `-i`) for speed; HEVC GOP boundary
/// alignment of ~1 s at the segment start is acceptable because the
/// player uses the persisted curve metadata for time mapping, not
/// frame-accurate window edges.
#[allow(clippy::too_many_arguments)]
fn encode_window(
    source: &Path,
    window_start_s: f64,
    window_duration_s: f64,
    rate: u32,
    keyframes_only: bool,
    encoder: Encoder,
    software_input: bool,
    output: &Path,
    ffmpeg_path: &str,
    cpu_pool_threads: Option<usize>,
    gpu_gate: &GpuGate<'_>,
    cancel: &CancelFlag,
    progress: &OnProgress<'_>,
) -> Result<(), AppError> {
    if output.exists() {
        let _ = fs::remove_file(output);
    }

    let scale_filter = encoder.scale_filter(software_input);
    let filter = encoder.output_filter(speed_curve::compose_window_filter(scale_filter, rate));

    let mut cmd = ffmpeg_command(ffmpeg_path);
    apply_loglevel_flags(&mut cmd);

    apply_input_flags(&mut cmd, encoder, software_input);
    if keyframes_only {
        apply_keyframes_only(&mut cmd);
    }

    cmd.arg("-ss")
        .arg(format!("{window_start_s:.3}"))
        .arg("-t")
        .arg(format!("{window_duration_s:.3}"))
        .arg("-i")
        .arg(source)
        .arg("-filter_complex")
        .arg(&filter)
        .arg("-map")
        .arg("[out]")
        // Without this, a window can run a frame or two past its length.
        .arg("-t")
        .arg(format!("{:.6}", window_duration_s / f64::from(rate)))
        .arg("-an");

    apply_encoder_flags(&mut cmd, encoder, cpu_pool_threads);

    cmd.arg(output);

    let length = window_duration_s / f64::from(rate);
    match run_encode(cmd, encoder, gpu_gate, cancel, length, progress) {
        Ok(()) => Ok(()),
        Err(e) => {
            if output.exists() {
                let _ = fs::remove_file(output);
            }
            Err(e)
        }
    }
}

/// Phase 3 of the multi-window pipeline: stream-copy concat the
/// per-window outputs into the final MP4. No re-encode — purely a
/// muxer pass. The concat-demuxer issue noted in the module-level
/// docs (it can't survive parameter changes mid-stream when feeding
/// NVDEC) doesn't apply here: stream copy bypasses the decoder
/// entirely, and all per-window outputs were produced by the same
/// encoder with identical parameters one moment apart.
///
/// Each window comes with its exact length, and the next one starts right
/// there. Files only hold whole frames, so going by their own lengths adds
/// up: 100 speed changes used to put the video 6-8 s behind the map at 60x.
fn concat_window_outputs(
    windows: &[(PathBuf, f64)],
    output: &Path,
    ffmpeg_path: &str,
    cancel: &CancelFlag,
) -> Result<(), AppError> {
    let parent = output.parent().ok_or_else(|| {
        AppError::Internal("multi-window concat output has no parent dir".into())
    })?;
    let list_path = parent.join("__multi_windows_list.txt");
    let list: String = windows
        .iter()
        .map(|(path, length_s)| {
            format!("{}duration {length_s:.6}\n", concat_list_entry(&path.to_string_lossy()))
        })
        .collect();
    fs::write(&list_path, list)
        .map_err(|e| AppError::Internal(format!("failed to write concat list: {e}")))?;

    let mut cmd = ffmpeg_command(ffmpeg_path);
    apply_loglevel_flags(&mut cmd);
    cmd.arg("-f")
        .arg("concat")
        .arg("-safe")
        .arg("0")
        .arg("-i")
        .arg(&list_path)
        .arg("-c")
        .arg("copy")
        .arg("-an")
        .arg(output);

    let result = run_ffmpeg_with_cancel(&mut cmd, cancel);
    let _ = fs::remove_file(&list_path);
    Ok(result?)
}

/// Write a concat-demuxer list file.
fn write_concat_list(paths: &[String], list_path: &Path) -> Result<(), AppError> {
    let content: String = paths.iter().map(|p| concat_list_entry(p)).collect();
    fs::write(list_path, content)
        .map_err(|e| AppError::Internal(format!("failed to write concat list: {e}")))
}

/// One `file` line of a concat-demuxer list. Paths are wrapped in single
/// quotes; embedded apostrophes are escaped per the demuxer's rules
/// (close quote, backslash-quote, reopen). Backslashes are left as
/// path separators on Windows — the demuxer treats them literally,
/// not as escape characters.
fn concat_list_entry(path: &str) -> String {
    format!("file '{}'\n", path.replace('\'', "'\\''"))
}

/// Apply the universal ffmpeg quiet-mode flags to a Command. Used by
/// every spawn site so we don't emit progress noise that the worker's
/// stderr drain would just have to throw away.
fn apply_loglevel_flags(cmd: &mut Command) {
    cmd.arg("-y")
        .arg("-hide_banner")
        .arg("-nostats")
        .arg("-loglevel")
        .arg("error");
}

/// Decode on the GPU when encoding there. Frames only stay in GPU memory
/// if `scale_cuda` is going to resize them.
fn apply_input_flags(cmd: &mut Command, encoder: Encoder, software_input: bool) {
    match encoder {
        Encoder::HevcVaapi { node } => {
            cmd.args(["-init_hw_device", &format!("vaapi=tv:/dev/dri/renderD{node}"),
                "-filter_hw_device", "tv"]);
            return;
        }
        Encoder::HevcQsv => {
            cmd.args(["-init_hw_device", "d3d11va=tv_intel:,vendor_id=0x8086",
                "-init_hw_device", "qsv=tv_qsv@tv_intel"]);
            return;
        }
        Encoder::HevcNvenc { .. } if !software_input => {}
        _ => return,
    }
    cmd.args(["-hwaccel", "cuda"]);
    if encoder.scale_filter(software_input) == "scale_cuda" {
        cmd.args(["-hwaccel_output_format", "cuda"]);
    }
}

/// Whether decoding only keyframes still fills every output frame. Output
/// runs at the source's frame rate, so at 60x a 30 fps video needs just one
/// frame every 2 s, and dashcams usually write a keyframe every second.
/// Decoding is the slowest step, so this makes 60x about 7 times faster
/// (4K, RTX 3080 Ti).
///
/// Short spans decode everything: with few keyframes inside, one could end
/// up with no frames at all, which fails the encode.
fn keyframes_suffice(spacing: Option<KeyframeSpacing>, rate: u32, span_s: f64) -> bool {
    const MIN_KEYFRAMES: f64 = 4.0;
    spacing.is_some_and(|k| {
        // The tolerance absorbs rounding in the file's timestamps.
        k.max_gap_s * k.fps <= f64::from(rate) * 1.01 && span_s >= k.max_gap_s * MIN_KEYFRAMES
    })
}

/// Skip everything but keyframes while decoding. Goes before `-i`.
fn apply_keyframes_only(cmd: &mut Command) {
    cmd.args(["-skip_frame", "nokey"]);
}

/// Apply the encoder-specific output args (codec, preset, quality).
/// Shared across the single-shot and per-window paths so the two
/// produce byte-identical encodes when fed equivalent input.
///
/// `-tag:v hvc1` is force-set on every HEVC output regardless of
/// encoder. ffmpeg's mp4 muxer defaults to writing `hev1` for libx265
/// output, but Safari / WKWebView (macOS) and parts of WebView2's
/// media path reject `hev1`-tagged HEVC and play only `hvc1`. The two
/// tags describe identical bitstreams (the parameter sets just live
/// inline vs. in the sample description); forcing `hvc1` costs
/// nothing and unlocks playback on the OS-level decoders the app
/// relies on.
fn apply_encoder_flags(cmd: &mut Command, encoder: Encoder, cpu_pool_threads: Option<usize>) {
    match encoder {
        Encoder::HevcNvenc { .. } => {
            cmd.arg("-c:v")
                .arg("hevc_nvenc")
                .arg("-preset")
                .arg("p5")
                .arg("-cq")
                .arg("26");
        }
        Encoder::HevcAmf => {
            cmd.args(["-c:v", "hevc_amf", "-usage", "transcoding", "-quality", "balanced",
                "-rc", "cqp", "-qp_i", "26", "-qp_p", "26", "-pix_fmt", "nv12"]);
        }
        Encoder::HevcQsv => {
            cmd.args(["-c:v", "hevc_qsv", "-preset", "medium", "-global_quality", "26",
                "-pix_fmt", "nv12"]);
        }
        Encoder::HevcVaapi { .. } => {
            cmd.args(["-c:v", "hevc_vaapi", "-qp", "26", "-async_depth", "1"]);
        }
        Encoder::LibX265 => {
            // x265's `pools=N` sizes the encoder's internal worker
            // pool. Without it, every ffmpeg spawns x265 with all-cores;
            // when the supervisor runs N parallel encodes the combined
            // thread count is N× the host's core count and the OS
            // scheduler thrashes. `pools=N` keeps each encode's slice
            // proportional. `cpu_pool_threads = None` (single-job
            // runs) lets x265 pick its own pool size unchanged.
            let mut x265_params = String::from("log-level=error");
            if let Some(threads) = cpu_pool_threads {
                if threads >= 1 {
                    x265_params.push_str(&format!(":pools={threads}"));
                }
            }
            cmd.arg("-c:v")
                .arg("libx265")
                .arg("-crf")
                .arg("26")
                .arg("-preset")
                .arg("medium")
                .arg("-x265-params")
                .arg(&x265_params);
        }
    }
    cmd.arg("-tag:v").arg("hvc1");
}

/// Run an encode command, going through the GPU memory gate when the
/// encoder uses the GPU. Relaunching the same command is safe because
/// `-y` overwrites whatever a failed attempt left behind.
/// `length_s` is how long the result plays, to turn ffmpeg's position into
/// a fraction for `progress`.
fn run_encode(
    mut cmd: Command,
    encoder: Encoder,
    gpu_gate: &GpuGate<'_>,
    cancel: &CancelFlag,
    length_s: f64,
    progress: &OnProgress<'_>,
) -> Result<(), AppError> {
    cmd.args(["-progress", "pipe:1"]);
    let report = |position_s: f64| {
        if length_s > 0.0 {
            progress((position_s / length_s).clamp(0.0, 1.0));
        }
    };
    let mut launch = || run_ffmpeg(&mut cmd, cancel, None, Some(&report));
    if encoder.uses_nvenc() {
        gpu_gate.run(cancel, launch)
    } else {
        Ok(launch()?)
    }
}

/// Spawn `cmd`, drain its stderr to a bounded tail, and poll `cancel`
/// every 500 ms until the child exits or the user aborts. On clean
/// exit returns `Ok(())`. On cancel returns
/// `AppError::Internal("cancelled")` — the literal string is
/// matched by the worker to distinguish cancel from a real failure.
/// On non-zero exit the error carries the last 8 lines of stderr.
///
/// The child's stdout is wired to /dev/null (`run_ffmpeg` can read progress
/// from it instead) and stderr is piped into
/// a `drain_to_tail` reader thread; this caps captured stderr at
/// 64 KB regardless of how chatty the child gets, which is the fix
/// for the parent-process OOM that hit when CUDA exhaustion made
/// ffmpeg emit one error line per frame.
fn run_ffmpeg_with_cancel(cmd: &mut Command, cancel: &CancelFlag) -> Result<(), RunError> {
    run_ffmpeg_with_deadline(cmd, cancel, None)
}

fn run_ffmpeg_with_deadline(
    cmd: &mut Command,
    cancel: &CancelFlag,
    timeout: Option<Duration>,
) -> Result<(), RunError> {
    run_ffmpeg(cmd, cancel, timeout, None)
}

/// `on_position` gets the output position in seconds about twice a second.
/// It needs `-progress pipe:1` on the command.
fn run_ffmpeg(
    cmd: &mut Command,
    cancel: &CancelFlag,
    timeout: Option<Duration>,
    on_position: Option<&dyn Fn(f64)>,
) -> Result<(), RunError> {
    let started = Instant::now();
    cmd.stdout(if on_position.is_some() { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| RunError::Other(AppError::Internal(format!("failed to spawn ffmpeg: {e}"))))?;

    const STDERR_TAIL_BYTES: usize = 64 * 1024;
    let stderr_handle = child
        .stderr
        .take()
        .map(|s| thread::spawn(move || drain_to_tail(s, STDERR_TAIL_BYTES)));

    // Read all the time, or ffmpeg would stall on a full pipe.
    let position_ms = Arc::new(AtomicU64::new(0));
    if let Some(stdout) = child.stdout.take() {
        let position_ms = position_ms.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(s) = parse_progress_line(&line) {
                    position_ms.store((s * 1000.0) as u64, Ordering::Relaxed);
                }
            }
        });
    }

    // Poll for exit or cancel. 500ms is a compromise between cancel
    // responsiveness and CPU wakeups — the worker-level progress
    // events already throttle at 250ms, so sub-second cancel is
    // plenty responsive for the user.
    let (cancelled, timed_out) = loop {
        let timed_out = timeout.is_some_and(|limit| started.elapsed() >= limit);
        if cancel.load(Ordering::Relaxed) || timed_out {
            let _ = child.kill();
            let _ = child.wait();
            break (true, timed_out);
        }
        match child.try_wait() {
            Ok(Some(_status)) => break (false, false),
            Ok(None) => {
                if let Some(report) = on_position {
                    report(position_ms.load(Ordering::Relaxed) as f64 / 1000.0);
                }
                thread::sleep(Duration::from_millis(500));
            }
            Err(e) => {
                return Err(RunError::Other(AppError::Internal(format!(
                    "error waiting on ffmpeg: {e}"
                ))));
            }
        }
    };

    let exit_status = child
        .wait()
        .map_err(|e| RunError::Other(AppError::Internal(format!("ffmpeg wait failed: {e}"))))?;

    let stderr_tail = stderr_handle
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();

    if timed_out {
        return Err(RunError::Other(AppError::Internal(
            "FFmpeg capability probe exceeded its deadline".into(),
        )));
    }
    if cancelled {
        return Err(RunError::Other(AppError::Internal("cancelled".into())));
    }

    if !exit_status.success() {
        let stderr = String::from_utf8_lossy(&stderr_tail).into_owned();
        let tail = tail_lines(&stderr, 8);
        return Err(RunError::Exit {
            error: AppError::Internal(format!("ffmpeg exited with {exit_status}: {tail}")),
            stderr,
        });
    }

    Ok(())
}

/// Read a child's stderr to EOF while keeping only the last
/// `max_bytes` of output in memory. Reads in 4 KB chunks; whenever the
/// buffer grows past 2× the cap, it drains the front half. The
/// amortized cost is O(total bytes read) and the steady-state memory
/// footprint is `2 * max_bytes` regardless of how chatty the child is.
pub(crate) fn drain_to_tail<R: std::io::Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::with_capacity(max_bytes.saturating_mul(2));
    let high_water = max_bytes.saturating_mul(2).max(8192);
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > high_water {
                    let drop = buf.len() - max_bytes;
                    buf.drain(..drop);
                }
            }
        }
    }
    if buf.len() > max_bytes {
        let drop = buf.len() - max_bytes;
        buf.drain(..drop);
    }
    buf
}

pub(crate) fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a fake ffmpeg into `dir`. A separate `cp` makes the file we run:
    /// if we had it open for writing, a program started by another test at
    /// that moment would hold it open too, and Linux would refuse to run it
    /// ("Text file busy").
    #[cfg(unix)]
    fn fake_ffmpeg(dir: &Path, script: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let source = dir.join("script");
        let binary = dir.join("synthetic-ffmpeg");
        fs::write(&source, script).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let copied = Command::new("cp").arg(&source).arg(&binary).status().unwrap();
        assert!(copied.success());
        binary.to_str().unwrap().to_string()
    }

    #[test]
    fn additional_encoders_keep_software_input() {
        for encoder in [Encoder::HevcAmf, Encoder::HevcQsv, Encoder::HevcVaapi { node: 129 }] {
            let mut command = Command::new("ffmpeg");
            apply_input_flags(&mut command, encoder, false);
            apply_encoder_flags(&mut command, encoder, None);
            let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
            assert!(args.iter().any(|arg| arg == encoder.as_str()));
            assert!(!args.iter().any(|arg| arg == "-hwaccel"));
            assert!(encoder.has_cpu_retry());
        }
        let vaapi = Encoder::HevcVaapi { node: 129 };
        assert_eq!(
            vaapi.output_filter("[0:v]scale=1920:-2[out]".into()),
            "[0:v]scale=1920:-2,format=nv12,hwupload[out]",
        );
    }

    #[test]
    #[cfg(unix)]
    fn additional_encoder_requires_a_successful_test_encode() {
        let dir = tempfile::tempdir().unwrap();
        let working = fake_ffmpeg(dir.path(), r#"#!/bin/sh
encountered_codec=
encountered_upload=
encountered_fixture=
for arg do
    case "$arg" in
        hevc_vaapi) encountered_codec=1;;
        *hwupload*) encountered_upload=1;;
        testsrc2=*) encountered_fixture=1;;
        -hwaccel) exit 1;;
    esac
done
test "$encountered_codec$encountered_upload$encountered_fixture" = 111
"#);
        let failing = tempfile::tempdir().unwrap();
        let unavailable = fake_ffmpeg(failing.path(), "#!/bin/sh\nexit 1\n");
        let encoder = Encoder::HevcVaapi { node: 128 };
        assert!(verify_additional_encoder(&working, encoder));
        assert!(!verify_additional_encoder(&unavailable, encoder));
    }

    #[test]
    #[cfg(unix)]
    fn compiled_nvenc_without_a_usable_device_falls_back_to_cpu() {
        let dir = tempfile::tempdir().unwrap();
        let binary = fake_ffmpeg(
            dir.path(),
            r#"#!/bin/sh
if [ "$1" = -version ]; then echo 'ffmpeg version synthetic'; exit 0; fi
if [ "$2" = -encoders ]; then echo 'hevc_nvenc libx265'; exit 0; fi
exit 1
"#,
        );
        let caps = probe_ffmpeg(&binary).unwrap();
        assert!(!caps.nvenc_hevc);
        assert!(matches!(Encoder::pick(&caps), Encoder::LibX265));
    }

    /// A fake ffmpeg that lists NVENC and runs `encode` for test encodes.
    /// `$DIR` is its own folder.
    #[cfg(unix)]
    fn nvenc_result_when(encode: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            r#"#!/bin/sh
DIR=$(dirname "$0")
if [ "$1" = -version ]; then echo 'ffmpeg version synthetic'; exit 0; fi
if [ "$2" = -encoders ]; then echo 'hevc_nvenc libx265'; exit 0; fi
if [ "$2" = -filters ]; then exit 0; fi
{encode}
"#
        );
        let binary = fake_ffmpeg(dir.path(), &script);
        probe_ffmpeg(&binary).unwrap().nvenc_hevc
    }

    #[test]
    fn finds_a_filter_by_its_exact_name() {
        let listing = " .. scale             V->V       Scale the input video.\n \
                       .. scale_vaapi       V->V       Like scale_cuda.\n";
        assert!(lists_filter(listing, "scale"));
        assert!(!lists_filter(listing, "scale_cuda"));
    }

    #[test]
    fn nvenc_without_the_gpu_filter_resizes_on_the_cpu() {
        let args = |scale_cuda, software_input| {
            let encoder = Encoder::HevcNvenc { scale_cuda };
            let mut cmd = Command::new("ffmpeg");
            apply_input_flags(&mut cmd, encoder, software_input);
            let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            (encoder.scale_filter(software_input), args.join(" "))
        };
        let on_gpu = "-hwaccel cuda -hwaccel_output_format cuda".to_string();
        assert_eq!(args(true, false), ("scale_cuda", on_gpu));
        assert_eq!(args(false, false), ("scale", "-hwaccel cuda".to_string()));
        assert_eq!(args(true, true), ("scale", String::new()));
    }

    #[test]
    #[cfg(unix)]
    fn one_failed_nvenc_test_is_tried_again() {
        assert!(nvenc_result_when(
            r#"[ -e "$DIR/failed" ] && exit 0; touch "$DIR/failed"; exit 1"#
        ));
    }

    #[test]
    #[cfg(unix)]
    fn a_gpu_that_is_only_out_of_memory_is_still_used() {
        assert!(nvenc_result_when(
            "echo 'cuvidCreateDecoder failed: CUDA_ERROR_OUT_OF_MEMORY' >&2; exit 1"
        ));
    }

    #[test]
    #[cfg(unix)]
    fn a_hung_capability_probe_is_terminated_and_reported() {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 60"]);
        let started = Instant::now();
        let error: AppError =
            run_ffmpeg_with_deadline(&mut command, &cancel, Some(Duration::from_millis(20)))
                .unwrap_err()
                .into();
        assert!(error.to_string().contains("deadline"));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    #[cfg(unix)]
    fn an_encode_reports_how_far_it_is() {
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo out_time_us=N/A; echo out_time_us=2500000; sleep 1.2"]);
        let seen = std::sync::Mutex::new(Vec::new());
        let gate = GpuGate::new(|_| {});
        run_encode(cmd, Encoder::LibX265, &gate, &cancel, 10.0, &|f| seen.lock().unwrap().push(f))
            .unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&0.25));
    }

    #[test]
    #[ignore = "requires explicit TRIPVIEWER_TEST_FFMPEG; synthetic external encode/decode"]
    fn real_ffmpeg_renders_two_hevc_segments_at_8x() {
        let binary = std::env::var("TRIPVIEWER_TEST_FFMPEG").expect("set TRIPVIEWER_TEST_FFMPEG");
        let dir = tempfile::tempdir().unwrap();
        let mut sources = Vec::new();
        for i in 0..2 {
            let path = dir.path().join(format!("synthetic-{i}.mp4"));
            let status = ffmpeg_command(&binary)
                .args([
                    "-y",
                    "-hide_banner",
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=size=320x180:rate=30:duration=1",
                    "-an",
                    "-c:v",
                    "libx265",
                    "-preset",
                    "ultrafast",
                    "-x265-params",
                    "pools=1:frame-threads=1:log-level=error",
                ])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
            sources.push(path.to_string_lossy().into_owned());
        }
        let output = dir.path().join("synthetic-timelapse.mp4");
        let curve = [CurveSegment {
            concat_start: 0.0,
            concat_end: 2.0,
            rate: 8,
        }];
        let args = EncodeArgs {
            ffmpeg_path: &binary,
            source_paths: &sources,
            output_path: &output,
            tier: Tier::Tier8x,
            channel: Channel::Front,
            encoder: Encoder::LibX265,
            curve: &curve,
            scratch_dir: dir.path(),
            cpu_pool_threads: Some(1),
            software_input: true,
            gpu_gate: &GpuGate::new(|_| {}),
            progress: &|_| {},
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        encode_trip_channel(&args, &cancel).unwrap();
        let meta = crate::metadata::mp4_probe::probe(&output).unwrap();
        assert!(meta.duration_s > 0.0 && meta.duration_s < 0.5);
        let decoded = ffmpeg_command(&binary)
            .args(["-nostdin", "-hide_banner", "-i"])
            .arg(&output)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(decoded.status.success(), "finished timelapse must decode");
        assert!(String::from_utf8_lossy(&decoded.stderr).contains("Video: hevc"));
        let caps = probe_ffmpeg(&binary).unwrap();
        eprintln!(
            "synthetic real FFmpeg probe: usable_nvenc={}",
            caps.nvenc_hevc
        );
    }

    #[test]
    fn keyframes_suffice_only_when_they_fill_every_output_frame() {
        let every = |max_gap_s, fps| Some(KeyframeSpacing { max_gap_s, fps });
        assert!(keyframes_suffice(every(1.0, 30.0), 60, 600.0));
        assert!(keyframes_suffice(every(2.0, 29.97), 60, 600.0));
        // Too few keyframes for the frame rate.
        assert!(!keyframes_suffice(every(1.0, 30.0), 16, 600.0));
        assert!(!keyframes_suffice(every(1.0, 30.0), 8, 600.0));
        assert!(!keyframes_suffice(every(4.0, 30.0), 60, 600.0));
        // Too short, or spacing unknown.
        assert!(!keyframes_suffice(every(1.0, 30.0), 60, 3.0));
        assert!(!keyframes_suffice(None, 60, 600.0));
    }

    /// Point TRIPVIEWER_TEST_CLIP at a recording with a keyframe every
    /// second. Uses NVENC when it works.
    #[test]
    #[ignore = "requires TRIPVIEWER_TEST_FFMPEG and TRIPVIEWER_TEST_CLIP"]
    fn real_ffmpeg_keeps_the_full_length_at_60x() {
        let binary = std::env::var("TRIPVIEWER_TEST_FFMPEG").expect("set TRIPVIEWER_TEST_FFMPEG");
        let clip = std::env::var("TRIPVIEWER_TEST_CLIP").expect("set TRIPVIEWER_TEST_CLIP");
        let source = mp4_probe::probe(Path::new(&clip)).unwrap();
        let spacing = mp4_probe::keyframe_spacing(Path::new(&clip));
        assert!(keyframes_suffice(spacing, 60, source.duration_s), "{spacing:?}");
        let encoder = Encoder::pick(&probe_ffmpeg(&binary).unwrap());
        let seg = |concat_start, concat_end, rate| CurveSegment { concat_start, concat_end, rate };
        let end = source.duration_s;
        // An event every 10 s, each 1.3 s long.
        let mut many = Vec::new();
        let mut at = 0.0;
        while at + 10.0 < end {
            many.push(seg(at, at + 8.7, 60));
            many.push(seg(at + 8.7, at + 10.0, 8));
            at += 10.0;
        }
        many.push(seg(at, end, 60));
        let curves = [
            many,
            vec![seg(0.0, end, 60)],
            vec![seg(0.0, 40.5, 60), seg(40.5, 55.5, 8), seg(55.5, 57.5, 60), seg(57.5, end, 60)],
        ];
        for curve in curves {
            let dir = tempfile::tempdir().unwrap();
            let output = dir.path().join("out.mp4");
            let args = EncodeArgs {
                ffmpeg_path: &binary,
                source_paths: std::slice::from_ref(&clip),
                output_path: &output,
                tier: Tier::Tier60x,
                channel: Channel::Front,
                encoder,
                curve: &curve,
                scratch_dir: dir.path(),
                cpu_pool_threads: None,
                software_input: false,
                gpu_gate: &GpuGate::new(|_| {}),
            progress: &|_| {},
            };
            let started = Instant::now();
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            encode_trip_channel(&args, &cancel).unwrap();
            let expected: f64 =
                curve.iter().map(|s| (s.concat_end - s.concat_start) / f64::from(s.rate)).sum();
            let actual = mp4_probe::probe(&output).unwrap().duration_s;
            eprintln!("{} parts: {actual:.3}s, expected {expected:.3}s, took {:?}", curve.len(), started.elapsed());
            // Rounding to whole frames must not add up across parts.
            assert!((actual - expected).abs() < 0.1, "{actual} vs {expected}");
        }
    }

    /// Same setup as the 60x test above.
    #[test]
    #[ignore = "requires TRIPVIEWER_TEST_FFMPEG and TRIPVIEWER_TEST_CLIP"]
    fn real_ffmpeg_makes_8x_and_16x_from_one_decode() {
        let binary = std::env::var("TRIPVIEWER_TEST_FFMPEG").expect("set TRIPVIEWER_TEST_FFMPEG");
        let clip = std::env::var("TRIPVIEWER_TEST_CLIP").expect("set TRIPVIEWER_TEST_CLIP");
        let end = mp4_probe::probe(Path::new(&clip)).unwrap().duration_s;
        let encoder = Encoder::pick(&probe_ffmpeg(&binary).unwrap());
        let seg = |concat_start, concat_end, rate| CurveSegment { concat_start, concat_end, rate };
        let fixed = vec![seg(0.0, end, 8)];
        // An event every 10 s, each 1 s long.
        let mut variable = Vec::new();
        let mut at = 0.0;
        while at + 10.0 < end {
            variable.push(seg(at, at + 9.0, 16));
            variable.push(seg(at + 9.0, at + 10.0, 1));
            at += 10.0;
        }
        variable.push(seg(at, end, 16));

        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let paths = [dirs[0].path().join("8x.mp4"), dirs[1].path().join("16x.mp4")];
        let gate = GpuGate::new(|_| {});
        let args = |i: usize, tier, curve| EncodeArgs {
            ffmpeg_path: &binary,
            source_paths: std::slice::from_ref(&clip),
            output_path: &paths[i],
            tier,
            channel: Channel::Front,
            encoder,
            curve,
            scratch_dir: dirs[i].path(),
            cpu_pool_threads: None,
            software_input: false,
            gpu_gate: &gate,
            progress: &|_| {},
        };
        let started = Instant::now();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        encode_shared(
            &[args(0, Tier::Tier8x, &fixed), args(1, Tier::Tier16x, &variable)],
            &cancel,
            &|_| {},
        )
        .unwrap();
        eprintln!("shared encode took {:?}", started.elapsed());
        for (i, curve) in [&fixed, &variable].into_iter().enumerate() {
            let expected: f64 =
                curve.iter().map(|s| (s.concat_end - s.concat_start) / f64::from(s.rate)).sum();
            let actual = mp4_probe::probe(&paths[i]).unwrap().duration_s;
            assert!((actual - expected).abs() < 0.15, "{actual} vs {expected}");
            assert_eq!(fs::read_dir(dirs[i].path()).unwrap().count(), 1, "temp files left");
        }
    }

    #[test]
    fn encoder_picks_nvenc_when_available() {
        let caps = FfmpegCapabilities {
            hardware_encoder: None,
            additional_encoder: None,
            version: "ffmpeg version 7.0".into(),
            nvenc_hevc: true,
            scale_cuda: true,
        };
        assert!(matches!(
            Encoder::pick(&caps),
            Encoder::HevcNvenc { scale_cuda: true }
        ));
        let caps = FfmpegCapabilities {
            hardware_encoder: None,
            additional_encoder: None,
            version: "ffmpeg version 7.0".into(),
            nvenc_hevc: false,
            scale_cuda: false,
        };
        assert!(matches!(Encoder::pick(&caps), Encoder::LibX265));
    }

}
