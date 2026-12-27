//! Thinkware (U3000 Pro) GPS decoder.
//!
//! The camera writes a text track (handler `text`, named "Ambarella EXT") with
//! ten samples per second. Each sample is a 2-byte big-endian length and then
//! text, with a GPS sentence in every tenth one:
//!
//! ```text
//! gsensori,4,2048,033,-196,-492;GNRMC,120000.000,A,4530.000000,N,...*14\r\n;CAR,0,...
//! ```
//!
//! The sentence is ordinary NMEA RMC without its leading `$`, checksum
//! included. Front and rear files carry the same data.
//!
//! Checked against one real 60 s clip: all 60 checksums were valid and the
//! speed matched the burned-in overlay. Older models without GPS have the same
//! track with no RMC sentence in it, so support is detected per file with
//! [`has_gps_track`] instead of being assumed for the brand.

use super::mp4_samples::{movie_duration_s, read_moov, track_samples};
use crate::error::AppError;
use crate::model::GpsPoint;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const KNOTS_TO_MPS: f64 = 1852.0 / 3600.0;
const FALLBACK_SAMPLES_PER_S: f64 = 10.0;
/// Real samples are about 140 bytes. Anything huge is a corrupt size.
const MAX_SAMPLE_LEN: u32 = 4096;
/// Three seconds of samples: enough to see whether RMC sentences are present.
const DETECT_SAMPLES: usize = 30;

/// Tolerant read: a damaged file yields the points before the damage.
pub fn extract(path: &Path) -> Result<Vec<GpsPoint>, AppError> {
    extract_with_policy(path, false)
}

/// Archival callers must not mistake a partial read for a complete track.
pub(crate) fn extract_complete(path: &Path) -> Result<Vec<GpsPoint>, AppError> {
    extract_with_policy(path, true)
}

fn extract_with_policy(path: &Path, complete: bool) -> Result<Vec<GpsPoint>, AppError> {
    let mut file = File::open(path)?;
    let Some(moov) = read_moov(&mut file)? else {
        if complete {
            return Err(AppError::Parse(
                "Thinkware GPS: missing or unreadable moov box".into(),
            ));
        }
        eprintln!("thinkware gps: no moov box in {}", path.display());
        return Ok(vec![]);
    };
    let samples = track_samples(&moov, b"text").unwrap_or_default();
    if samples.is_empty() {
        return Ok(vec![]);
    }
    let duration_s =
        movie_duration_s(&moov).unwrap_or(samples.len() as f64 / FALLBACK_SAMPLES_PER_S);
    let step = duration_s / samples.len() as f64;

    let mut points = Vec::new();
    for (idx, &(offset, size)) in samples.iter().enumerate() {
        match read_sample(&mut file, offset, size) {
            Ok(sample) => points.extend(parse_rmc(&sample, idx as f64 * step)),
            Err(e) if complete => return Err(e.into()),
            Err(_) => break,
        }
    }
    Ok(points)
}

/// Does this file have GPS sentences, with or without a satellite fix?
pub fn has_gps_track(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(Some(moov)) = read_moov(&mut file) else {
        return false;
    };
    track_samples(&moov, b"text")
        .unwrap_or_default()
        .iter()
        .take(DETECT_SAMPLES)
        .any(|&(offset, size)| {
            read_sample(&mut file, offset, size).is_ok_and(|s| rmc_sentence(&s).is_some())
        })
}

fn read_sample(file: &mut File, offset: u64, size: u32) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; size.min(MAX_SAMPLE_LEN) as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// The RMC sentence from its talker id up to the checksum, if the checksum
/// is right.
fn rmc_sentence(sample: &[u8]) -> Option<&str> {
    let start = sample.windows(4).position(|w| w == b"RMC,")?.checked_sub(2)?;
    let rest = &sample[start..];
    let star = rest.iter().position(|&b| b == b'*')?;
    let expected = std::str::from_utf8(rest.get(star + 1..star + 3)?).ok()?;
    let actual = rest[..star].iter().fold(0u8, |sum, b| sum ^ b);
    if u8::from_str_radix(expected, 16).ok()? != actual {
        return None;
    }
    std::str::from_utf8(&rest[..star]).ok()
}

fn parse_rmc(sample: &[u8], t_offset_s: f64) -> Option<GpsPoint> {
    let fields: Vec<&str> = rmc_sentence(sample)?.split(',').collect();
    if *fields.get(2)? != "A" {
        return None; // no satellite fix
    }
    let lat = coordinate(fields.get(3)?, fields.get(4)?, "N", "S", 90.0)?;
    let lon = coordinate(fields.get(5)?, fields.get(6)?, "E", "W", 180.0)?;
    if lat == 0.0 && lon == 0.0 {
        return None;
    }
    let number = |i: usize| -> f64 {
        fields
            .get(i)
            .and_then(|f| f.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0)
    };
    Some(GpsPoint {
        t_offset_s,
        lat,
        lon,
        speed_mps: number(7) * KNOTS_TO_MPS,
        heading_deg: number(8) % 360.0,
        altitude_m: 0.0,
        fix_ok: true,
    })
}

/// NMEA `dddmm.mmmm` plus a hemisphere letter, as signed decimal degrees.
fn coordinate(value: &str, hemi: &str, positive: &str, negative: &str, max: f64) -> Option<f64> {
    let v: f64 = value.parse().ok()?;
    let degrees = (v / 100.0).floor();
    let decimal = degrees + (v - degrees * 100.0) / 60.0;
    if !(0.0..=max).contains(&decimal) {
        return None;
    }
    match hemi {
        h if h == positive => Some(decimal),
        h if h == negative => Some(-decimal),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gps::mp4_samples::test_support::write_clip;

    fn sample(sentence: Option<&str>) -> Vec<u8> {
        let mut text = String::from("gsensori,4,2048,033,-196,-492;");
        if let Some(s) = sentence {
            let sum = s.bytes().fold(0u8, |sum, b| sum ^ b);
            text += &format!("{s}*{sum:02X}\r\n;");
        }
        text += "CAR,0,0,0,0.0,0,0,0,0,0,0,0,0";
        let mut out = (text.len() as u16).to_be_bytes().to_vec();
        out.extend_from_slice(text.as_bytes());
        out
    }

    fn rmc(status: &str, lat: &str, ns: &str, lon: &str, ew: &str, knots: &str) -> Vec<u8> {
        sample(Some(&format!(
            "GNRMC,120000.000,{status},{lat},{ns},{lon},{ew},{knots},271.61,010126,,,A,V"
        )))
    }

    #[test]
    fn decodes_position_speed_heading_and_time() {
        let samples = [
            rmc("A", "4530.000000", "N", "01030.000000", "E", "0.00"),
            sample(None),
            rmc("A", "4530.300000", "S", "12315.000000", "W", "19.4384"),
            sample(None),
        ];
        let clip = write_clip(b"text", &samples, 2000);
        for pts in [extract(clip.path()), extract_complete(clip.path())] {
            let pts = pts.unwrap();
            assert_eq!(pts.len(), 2);
            assert!((pts[0].lat - 45.5).abs() < 1e-9);
            assert!((pts[0].lon - 10.5).abs() < 1e-9);
            assert_eq!(pts[0].t_offset_s, 0.0);
            assert!((pts[1].lat + 45.505).abs() < 1e-9);
            assert!((pts[1].lon + 123.25).abs() < 1e-9);
            assert!((pts[1].speed_mps - 10.0).abs() < 1e-3);
            assert!((pts[1].heading_deg - 271.61).abs() < 1e-9);
            assert!((pts[1].t_offset_s - 1.0).abs() < 1e-9);
        }
        assert!(has_gps_track(clip.path()));
    }

    #[test]
    fn no_fix_gives_no_points_but_still_counts_as_gps() {
        let clip = write_clip(b"text", &[rmc("V", "", "", "", "", "")], 100);
        assert!(extract_complete(clip.path()).unwrap().is_empty());
        assert!(has_gps_track(clip.path()));
    }

    #[test]
    fn a_track_without_sentences_is_not_gps() {
        let clip = write_clip(b"text", &[sample(None), sample(None)], 200);
        assert!(extract_complete(clip.path()).unwrap().is_empty());
        assert!(!has_gps_track(clip.path()));
        let other = write_clip(b"soun", &[rmc("A", "4530.0", "N", "01030.0", "E", "0")], 100);
        assert!(!has_gps_track(other.path()));
    }

    #[test]
    fn damaged_sentences_are_ignored() {
        let mut bad = rmc("A", "4530.000000", "N", "01030.000000", "E", "0.00");
        let i = bad.windows(4).position(|w| w == b"4530").unwrap();
        bad[i] = b'5';
        let clip = write_clip(b"text", &[bad, b"\0\x04RMC,".to_vec(), vec![]], 300);
        assert!(extract(clip.path()).unwrap().is_empty());
        let out_of_range = rmc("A", "9930.0", "N", "01030.0", "E", "0");
        assert!(parse_rmc(&out_of_range, 0.0).is_none());
    }

    #[test]
    fn truncated_file_keeps_early_points_only_when_tolerant() {
        let s = rmc("A", "4530.000000", "N", "01030.000000", "E", "0.00");
        let clip = write_clip(b"text", &[s.clone(), s], 1000);
        let len = clip.as_file().metadata().unwrap().len();
        clip.as_file().set_len(len - 10).unwrap();
        assert_eq!(extract(clip.path()).unwrap().len(), 1);
        assert!(extract_complete(clip.path()).is_err());
    }
}
