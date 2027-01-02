use crate::error::AppError;
use crate::model::ChannelMeta;
use mp4::{MediaType, Mp4Reader, TrackType};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Open an MP4, ignoring leftovers after a complete video. A Wolf Box G930
/// doesn't shorten its preallocated files, so tens of megabytes of old data can
/// follow. The `mp4` crate takes that for a damaged box.
fn open_mp4(path: &Path) -> mp4::Result<Mp4Reader<BufReader<File>>> {
    let open = |size| Mp4Reader::read_header(BufReader::new(File::open(path)?), size);
    open(std::fs::metadata(path)?.len()).or_else(|e| match complete_video_end(path) {
        Some(end) => open(end),
        None => Err(e),
    })
}

/// Where the last box of a plain `ftyp`, `moov`, `mdat` file ends. `None` if
/// one of them is missing or cut short, or the file has any other boxes.
pub(crate) fn complete_video_end(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let (mut pos, mut moov, mut mdat) = (0u64, false, false);
    while !(moov && mdat) {
        let mut header = [0u8; 16];
        file.seek(SeekFrom::Start(pos)).ok()?;
        file.read_exact(&mut header[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().ok()?));
        if size == 1 {
            file.read_exact(&mut header[8..]).ok()?;
            size = u64::from_be_bytes(header[8..].try_into().ok()?);
        }
        match &header[4..8] {
            b"moov" => moov = true,
            b"mdat" => mdat = true,
            b"ftyp" | b"free" => {}
            _ => return None,
        }
        pos = pos.checked_add(size).filter(|&end| size >= 8 && end <= len)?;
    }
    Some(pos)
}

pub fn probe(path: &Path) -> Result<ChannelMeta, AppError> {
    File::open(path)?; // a file that can't be opened isn't a damaged one
    // Intentionally *not* prefixing with the path — callers carry the
    // path separately (see `ScanError.path`), and the scan classifier
    // substring-matches the raw mp4-crate message to pick a category.
    let mp4 = open_mp4(path).map_err(|e| AppError::Parse(e.to_string()))?;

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
    let mp4 = open_mp4(path).ok()?;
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
    let mp4 = open_mp4(path).ok()?;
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

/// When the video can be decoded from scratch for the second time, in seconds.
/// Infinite if it has only one keyframe, `None` if the index can't be read or
/// doesn't say.
pub fn second_keyframe_s(path: &Path) -> Option<f64> {
    let mp4 = open_mp4(path).ok()?;
    let track = mp4
        .tracks()
        .values()
        .find(|t| matches!(t.track_type(), Ok(TrackType::Video)))?;
    let stbl = &track.trak.mdia.minf.stbl;
    let Some(&second) = stbl.stss.as_ref()?.entries.get(1) else {
        return Some(f64::INFINITY);
    };
    let mut before = u64::from(second.checked_sub(1)?);
    let mut ticks = 0;
    for entry in &stbl.stts.entries {
        let count = before.min(u64::from(entry.sample_count));
        ticks += count * u64::from(entry.sample_delta);
        before -= count;
    }
    let timescale = track.trak.mdia.mdhd.timescale;
    (timescale > 0).then(|| ticks as f64 / f64::from(timescale))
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

    fn mp4_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(8 + body.len() as u32).to_be_bytes(), &typ[..], body].concat()
    }

    fn video_end(bytes: &[u8]) -> Option<u64> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        complete_video_end(file.path())
    }

    #[test]
    fn leftovers_after_a_complete_video_are_ignored() {
        let start = [mp4_box(b"ftyp", b"isom"), mp4_box(b"free", b"")].concat();
        let (moov, mdat) = (mp4_box(b"moov", &[0; 20]), mp4_box(b"mdat", &[0; 40]));
        let video = [start.clone(), moov.clone(), mdat.clone()].concat();
        let end = Some(video.len() as u64);
        assert_eq!(video_end(&video), end);
        assert_eq!(video_end(&[&video[..], &[0xff; 30]].concat()), end);
        assert_eq!(video_end(&[start.clone(), mdat.clone(), moov.clone()].concat()), end);

        assert_eq!(video_end(&video[..video.len() - 1]), None, "cut short");
        assert_eq!(video_end(&[start.clone(), mdat.clone()].concat()), None, "no index");
        let fragment = mp4_box(b"moof", &[0; 8]);
        assert_eq!(video_end(&[start, moov, fragment, mdat].concat()), None, "fragmented");
    }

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
