use crate::error::AppError;
use crate::model::ChannelMeta;
use mp4::{MediaType, TrackType, read_mp4};
use std::fs::File;
use std::path::Path;

pub fn probe(path: &Path) -> Result<ChannelMeta, AppError> {
    if super::avi::is_avi(path) {
        return super::avi::probe(path);
    }
    let file = File::open(path)?;
    // Intentionally *not* prefixing with the path — callers carry the
    // path separately (see `ScanError.path`), and the scan classifier
    // substring-matches the raw mp4-crate message to pick a category.
    let mp4 = read_mp4(file).map_err(|e| AppError::Parse(e.to_string()))?;

    let tracks = mp4.tracks();

    let video_track = tracks
        .values()
        .find(|t| matches!(t.track_type(), Ok(TrackType::Video)))
        .ok_or_else(|| AppError::NotVideo(path.to_string_lossy().into_owned()))?;

    let duration_s = video_track.duration().as_secs_f64();
    let width = video_track.width() as u32;
    let height = video_track.height() as u32;

    let fps = video_track.frame_rate();
    let (fps_num, fps_den) = rational_fps(fps);

    let codec = match video_track.media_type() {
        Ok(MediaType::H264) => "h264",
        Ok(MediaType::H265) => "hevc",
        Ok(MediaType::VP9) => "vp9",
        _ => "unknown",
    }
    .to_string();

    let has_gpmd_track = tracks.values().any(|t| {
        let ht = t.trak.mdia.hdlr.handler_type.value;
        ht != *b"vide" && ht != *b"soun" && ht != *b"sbtl" && ht != [0, 0, 0, 0]
    });

    Ok(ChannelMeta {
        duration_s,
        width,
        height,
        fps_num,
        fps_den,
        codec,
        has_gpmd_track,
    })
}

fn rational_fps(fps: f64) -> (u32, u32) {
    if !fps.is_finite() || fps <= 0.0 {
        return (0, 1);
    }
    if (fps - fps.round()).abs() < 0.01 {
        return (fps.round() as u32, 1);
    }
    // NTSC-style 29.97 / 59.94 / 23.976 families
    let ntsc = fps * 1001.0 / 1000.0;
    if (ntsc - ntsc.round()).abs() < 0.01 {
        return (ntsc.round() as u32 * 1000, 1001);
    }
    ((fps * 1000.0).round() as u32, 1000)
}

/// Ticks per second of the video track's clock. `None` if unreadable.
pub fn video_timescale(path: &Path) -> Option<u32> {
    let mp4 = read_mp4(File::open(path).ok()?).ok()?;
    let track = mp4
        .tracks()
        .values()
        .find(|t| matches!(t.track_type(), Ok(TrackType::Video)))?;
    Some(track.timescale())
}

/// How often a video can be decoded from scratch, for callers that want to
/// skip the frames in between.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyframeSpacing {
    /// Longest stretch, in seconds, from one keyframe to the next (or to
    /// the end of the video).
    pub max_gap_s: f64,
    pub fps: f64,
}

/// Read keyframe spacing from the MP4 index, without decoding. `None` when
/// the file can't be read or the index doesn't say.
pub fn keyframe_spacing(path: &Path) -> Option<KeyframeSpacing> {
    let mp4 = read_mp4(File::open(path).ok()?).ok()?;
    let track = mp4
        .tracks()
        .values()
        .find(|t| matches!(t.track_type(), Ok(TrackType::Video)))?;
    let stbl = &track.trak.mdia.minf.stbl;
    let deltas: Vec<(u32, u32)> = stbl
        .stts
        .entries
        .iter()
        .map(|e| (e.sample_count, e.sample_delta))
        .collect();
    let max_gap_s = max_keyframe_gap_s(
        &deltas,
        &stbl.stss.as_ref()?.entries,
        track.trak.mdia.mdhd.timescale,
    )?;
    let fps = track.frame_rate();
    (fps.is_finite() && fps > 0.0).then_some(KeyframeSpacing { max_gap_s, fps })
}

/// `deltas` is the `stts` table (sample count, ticks per sample) and
/// `keyframes` the `stss` table (sample numbers, counted from 1).
fn max_keyframe_gap_s(deltas: &[(u32, u32)], keyframes: &[u32], timescale: u32) -> Option<f64> {
    if timescale == 0 || keyframes.is_empty() {
        return None;
    }
    let mut remaining = keyframes.iter().map(|&n| u64::from(n)).peekable();
    let mut first_sample = 1u64;
    let mut run_start = 0u64;
    let mut last_keyframe = 0u64;
    let mut max_gap = 0u64;
    for &(count, delta) in deltas {
        let (count, delta) = (u64::from(count), u64::from(delta));
        while let Some(n) = remaining.next_if(|&n| n < first_sample + count) {
            let at = run_start + n.checked_sub(first_sample)? * delta;
            max_gap = max_gap.max(at - last_keyframe);
            last_keyframe = at;
        }
        first_sample += count;
        run_start += count * delta;
    }
    max_gap = max_gap.max(run_start - last_keyframe);
    Some(max_gap as f64 / f64::from(timescale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframe_gap_is_the_longest_one() {
        // 30 fps, keyframes at 0, 1 and 3 s, ending at 4 s.
        let gap = max_keyframe_gap_s(&[(120, 1000)], &[1, 31, 91], 30_000);
        assert_eq!(gap, Some(2.0));
    }

    #[test]
    fn keyframe_gap_counts_the_end_and_changes_in_frame_length() {
        // One second at 30 fps, then two at 10 fps with no keyframe after 1 s.
        let gap = max_keyframe_gap_s(&[(30, 1000), (20, 3000)], &[1, 31], 30_000);
        assert_eq!(gap, Some(2.0));
    }

    #[test]
    fn keyframe_gap_is_unknown_without_keyframes() {
        assert_eq!(max_keyframe_gap_s(&[(30, 1000)], &[], 30_000), None);
        assert_eq!(max_keyframe_gap_s(&[(30, 1000)], &[1], 0), None);
    }
}
