//! Wolf Box G930 GPS decoder.
//!
//! Unlike other Wolf Box cameras, the G930 has two `meta` tracks: one with a
//! single JPEG thumbnail, and one with a 120-byte little-endian record about
//! every second. Worked out from 276 clips, by comparing them with the
//! `.NMEA` files the camera writes beside them:
//!
//! ```text
//! 0x10  i16  altitude, metres
//! 0x14  u16  speed, km/h
//! 0x19  u8   hour, minute, second, one byte each
//! 0x1c  u8   heading / 2, degrees
//! 0x1d  u8   1 with a satellite fix
//! 0x68  f64  latitude,  signed `ddmm.mmmm`
//! 0x70  f64  longitude, signed `dddmm.mmmm`
//! ```
//!
//! - Speed and heading are one record late: they belong to the position before.
//! - Time points by the sample's place in the video. The record's own clock
//!   can jump by hours at the first fix.

use super::mp4_samples::{read_moov, read_sample, timed_tracks};
use crate::error::AppError;
use crate::model::GpsPoint;
use std::fs::File;
use std::path::Path;

const RECORD_LEN: u32 = 120;
const KMH_TO_MPS: f64 = 1.0 / 3.6;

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
            return Err(AppError::Parse("G930 GPS: missing or unreadable moov box".into()));
        }
        eprintln!("g930 gps: no moov box in {}", path.display());
        return Ok(vec![]);
    };
    let records = timed_tracks(&moov, b"meta")
        .into_iter()
        .find(|samples| samples.iter().all(|s| s.size == RECORD_LEN))
        .unwrap_or_default();

    let mut fixes = Vec::with_capacity(records.len());
    for sample in records {
        match read_sample(&mut file, sample.offset, sample.size) {
            Ok(record) => fixes.push(parse_record(&record, sample.time_s)),
            Err(e) if complete => return Err(e.into()),
            Err(_) => break,
        }
    }
    for i in 1..fixes.len() {
        let (before, after) = fixes.split_at_mut(i);
        if let (Some(point), Some(next)) = (&mut before[i - 1], &after[0]) {
            point.speed_mps = next.speed_mps;
            point.heading_deg = next.heading_deg;
        }
    }
    Ok(fixes.into_iter().flatten().collect())
}

/// `None` without a satellite fix.
fn parse_record(record: &[u8], t_offset_s: f64) -> Option<GpsPoint> {
    let float = |at: usize| Some(f64::from_le_bytes(record.get(at..at + 8)?.try_into().ok()?));
    let lat = to_degrees(float(0x68)?);
    let lon = to_degrees(float(0x70)?);
    let on_earth = (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon);
    if record[0x1d] != 1 || !on_earth || (lat == 0.0 && lon == 0.0) {
        return None;
    }
    Some(GpsPoint {
        t_offset_s,
        lat,
        lon,
        speed_mps: f64::from(u16::from_le_bytes([record[0x14], record[0x15]])) * KMH_TO_MPS,
        heading_deg: f64::from(record[0x1c]) * 2.0 % 360.0,
        altitude_m: f64::from(i16::from_le_bytes([record[0x10], record[0x11]])),
        fix_ok: true,
    })
}

/// Signed `dddmm.mmmm` as decimal degrees.
fn to_degrees(value: f64) -> f64 {
    let degrees = (value / 100.0).trunc();
    degrees + (value - degrees * 100.0) / 60.0
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::gps::mp4_samples::test_support::{write_clip, write_tracks};

    /// A record with a fix. Coordinates are `ddmm.mmmm`.
    pub(crate) fn record(lat: f64, lon: f64, kmh: u16, heading: u16) -> Vec<u8> {
        let mut r = vec![0u8; RECORD_LEN as usize];
        r[0x10..0x12].copy_from_slice(&(-12i16).to_le_bytes());
        r[0x14..0x16].copy_from_slice(&kmh.to_le_bytes());
        r[0x1c] = (heading / 2) as u8;
        r[0x1d] = 1;
        r[0x68..0x70].copy_from_slice(&lat.to_le_bytes());
        r[0x70..0x78].copy_from_slice(&lon.to_le_bytes());
        r
    }

    /// What the camera writes while it looks for satellites.
    fn no_fix() -> Vec<u8> {
        let mut r = record(4_294_967_295.0, 4_294_967_295.0, 0, 0);
        r[0x10..0x14].fill(0xff);
        r[0x1c..0x1e].copy_from_slice(&[0xff, 0]);
        r
    }

    #[test]
    fn decodes_position_and_altitude_on_every_side_of_the_globe() {
        let records = [record(4530.0, 1030.0, 0, 0), record(-4530.3, -12315.0, 0, 0)];
        let clip = write_clip(b"meta", &records, 2000);
        for points in [extract(clip.path()), extract_complete(clip.path())] {
            let points = points.unwrap();
            assert_eq!((points[0].lat, points[0].lon), (45.5, 10.5));
            assert!((points[1].lat + 45.505).abs() < 1e-9);
            assert!((points[1].lon + 123.25).abs() < 1e-9);
            assert_eq!(points[0].altitude_m, -12.0);
            assert!(points[0].fix_ok);
        }
    }

    #[test]
    fn speed_and_heading_come_from_the_next_record() {
        let records = [
            record(4530.0, 1030.0, 0, 0),
            record(4530.1, 1030.0, 36, 90),
            no_fix(),
            record(4530.2, 1030.0, 72, 270),
        ];
        let clip = write_clip(b"meta", &records, 4000);
        let motion: Vec<(f64, f64)> = extract(clip.path())
            .unwrap()
            .iter()
            .map(|p| (p.speed_mps.round(), p.heading_deg))
            .collect();
        // The last two have no fix after them, so they keep their own.
        assert_eq!(motion, [(10.0, 90.0), (10.0, 90.0), (20.0, 270.0)]);
    }

    #[test]
    fn a_late_fix_keeps_its_place_in_the_video() {
        let records = [no_fix(), no_fix(), record(4530.0, 1030.0, 0, 0), record(4530.1, 1030.0, 0, 0)];
        let thumbnail = [b"\xff\xd8\xff\xe0 JFIF".to_vec()];
        let clip = write_tracks(&[
            (b"meta", &thumbnail, &[4000]),
            (b"meta", &records, &[500, 1500, 1000, 1000]),
        ]);
        let times: Vec<f64> =
            extract(clip.path()).unwrap().iter().map(|p| p.t_offset_s).collect();
        assert_eq!(times, [2.0, 3.0]);
    }

    #[test]
    fn a_clip_without_usable_fixes_has_no_points() {
        let records = [no_fix(), record(0.0, 0.0, 0, 0), record(9100.0, 1030.0, 0, 0)];
        let clip = write_clip(b"meta", &records, 3000);
        assert!(extract_complete(clip.path()).unwrap().is_empty());
        let clip = write_clip(b"text", &[vec![1, 2, 3]], 1000);
        assert!(extract_complete(clip.path()).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_clip_is_an_error_only_for_complete_reads() {
        let records = [record(4530.0, 1030.0, 0, 0), record(4530.1, 1030.0, 0, 0)];
        let clip = write_clip(b"meta", &records, 2000);
        let len = clip.as_file().metadata().unwrap().len();
        clip.as_file().set_len(len - 10).unwrap();
        assert_eq!(extract(clip.path()).unwrap().len(), 1);
        assert!(extract_complete(clip.path()).is_err());

        clip.as_file().set_len(0).unwrap();
        assert!(extract(clip.path()).unwrap().is_empty());
        assert!(extract_complete(clip.path()).is_err());
    }
}
