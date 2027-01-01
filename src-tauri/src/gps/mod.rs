//! GPS extraction — dispatches to a brand-specific decoder based on
//! `CameraKind` since each dashcam stores GPS in its own proprietary layout.

pub(crate) mod cache;
pub mod g930;
pub mod mai70;
pub(crate) mod mai70_log;
pub mod miltona;
mod mp4_samples;
pub mod progressive;
pub mod shenshu;
pub mod thinkware;
pub mod viofo;
mod viofo_timing;

use crate::archive::{require_db, ArchiveSlot};
use crate::error::AppError;
use crate::model::GpsPoint;
use crate::scan::naming::{is_g930, CameraKind};
use rayon::prelude::*;
use serde::Deserialize;
use std::path::Path;
use tauri::State;

/// Bump when shenshu/miltona decoders change semantics so previously
/// archived GPS becomes stale. The encoder's `has_current` probe and the
/// startup backfill both compare against this; rows below the current
/// version are re-extracted on the next encode (or backfill pass) when
/// the original MP4 is still on disk.
///
/// v2: trip-stitched GPS now trims each segment's points to the
/// segment's video duration. Parking-mode clips embed GPS for the whole
/// parked interval (~90 min) into a ~180s video; the untrimmed points
/// pushed later segments backwards in concat time, producing a
/// non-monotonic track that desynced the map from the video. All v1
/// rows must be re-stitched.
pub const GPS_PARSER_VERSION: i32 = 2;

/// A single path plus the camera brand the scanner identified for it. The
/// frontend builds one of these per segment (by pairing each master channel's
/// file path with its segment's `cameraKind`) and submits them in a batch.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpsRequest {
    pub path: String,
    pub camera_kind: CameraKind,
}

#[tauri::command]
pub async fn extract_gps(path: String, camera_kind: CameraKind) -> Result<Vec<GpsPoint>, AppError> {
    extract_for_kind(Path::new(&path), camera_kind)
}

#[derive(Clone)]
enum Decoded {
    Other(Vec<GpsPoint>),
    /// Points with their UTC, which the check between clips needs.
    Viofo(Vec<viofo::TimedGpsPoint>),
}

impl Decoded {
    fn into_points(self) -> Vec<GpsPoint> {
        match self {
            Decoded::Other(points) => points,
            Decoded::Viofo(points) => points.into_iter().map(|p| p.point).collect(),
        }
    }
}

/// Read one clip completely, or fail. Goes through the cache.
fn decode_complete(request: &GpsRequest) -> Result<Decoded, AppError> {
    let (path, kind) = (Path::new(&request.path), request.camera_kind);
    let key = cache::key(path, kind);
    let decoded = match key.as_ref().and_then(cache::get) {
        Some(decoded) => decoded,
        None => {
            let decoded = match kind {
                CameraKind::Viofo => Decoded::Viofo(viofo::extract_video_timed(path)?),
                CameraKind::WolfBox if is_g930(path) => {
                    Decoded::Other(g930::extract_complete(path)?)
                }
                CameraKind::WolfBox => Decoded::Other(shenshu::extract_complete(path)?),
                CameraKind::Mai70 => Decoded::Other(mai70::extract_complete(path)?),
                CameraKind::Thinkware => Decoded::Other(thinkware::extract_complete(path)?),
                CameraKind::Miltona | CameraKind::Gm | CameraKind::Generic => {
                    Decoded::Other(extract_tolerant(path, kind)?)
                }
            };
            if let Some(key) = &key {
                cache::put(key, &decoded);
            }
            decoded
        }
    };
    with_camera_log(path, kind, decoded)
}

/// For playback: a damaged clip yields the points before the damage.
fn decode_live(request: &GpsRequest) -> Result<Decoded, AppError> {
    let (path, kind) = (Path::new(&request.path), request.camera_kind);
    decode_complete(request).or_else(|_| {
        with_camera_log(path, kind, Decoded::Other(extract_tolerant(path, kind)?))
    })
}

/// Some 70mai cameras keep GPS in a log beside the clips. That isn't cached,
/// because the log can arrive after the clip.
fn with_camera_log(path: &Path, kind: CameraKind, decoded: Decoded) -> Result<Decoded, AppError> {
    match decoded {
        Decoded::Other(points) if kind == CameraKind::Mai70 && points.is_empty() => {
            Ok(Decoded::Other(mai70_log::points_for_clip(path)?))
        }
        decoded => Ok(decoded),
    }
}

/// Read every clip completely, in order. Each clip that can't be read is an
/// error of its own, so callers never mistake it for a clip without GPS.
pub(crate) fn extract_clips(requests: &[GpsRequest]) -> Vec<Result<Vec<GpsPoint>, AppError>> {
    extract_clips_with(requests, decode_complete)
}

fn extract_clips_with(
    requests: &[GpsRequest],
    decode: impl Fn(&GpsRequest) -> Result<Decoded, AppError> + Sync,
) -> Vec<Result<Vec<GpsPoint>, AppError>> {
    let (mut clips, errors): (Vec<Decoded>, Vec<Option<AppError>>) = requests
        .par_iter()
        .map(|request| match decode(request) {
            Ok(clip) => (clip, None),
            Err(e) => {
                let e = format!("GPS read failed for {}: {e}", request.path);
                (Decoded::Other(vec![]), Some(AppError::Internal(e)))
            }
        })
        .unzip();
    validate_boundaries(requests, &mut clips);
    clips
        .into_iter()
        .zip(errors)
        .map(|(clip, error)| match error {
            Some(e) => Err(e),
            None => Ok(clip.into_points()),
        })
        .collect()
}

/// Validate adjacent VIOFO boundaries before discarding UTC evidence. Clips
/// must be in recording order.
fn validate_boundaries(requests: &[GpsRequest], clips: &mut [Decoded]) {
    for index in 0..clips.len().saturating_sub(1) {
        let (left, right) = clips.split_at_mut(index + 1);
        if let (Decoded::Viofo(left), Decoded::Viofo(right)) = (&mut left[index], &mut right[0]) {
            viofo::validate_boundary(
                &requests[index].path,
                left,
                &requests[index + 1].path,
                right,
            );
        }
    }
}

/// Load archived trip-stitched GPS from the DB. Returns an empty vec
/// when no row exists for the trip — the frontend treats that as the
/// signal to fall back to the per-segment `extract_gps_batch` path
/// (which only succeeds when originals are still on disk).
#[tauri::command]
pub async fn load_trip_gps(
    trip_id: String,
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<GpsPoint>, AppError> {
    let db = require_db(&slot)?;
    let conn = db
        .lock()
        .map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
    Ok(crate::db::trip_gps::load(&conn, &trip_id)?.unwrap_or_default())
}

/// Write a diagnostic dump of a Miltona file's `gps0` atom. Used by the
/// "Export GPS debug" UI button to collect ground-truth samples while the
/// lat/lon encoding is still being finalized.
#[tauri::command]
pub async fn dump_miltona_gps_debug(path: String) -> Result<String, AppError> {
    let out = miltona::dump_debug(Path::new(&path))?;
    Ok(out.to_string_lossy().into_owned())
}

/// One clip's points. A damaged clip yields those before the damage.
pub fn extract_for_kind(path: &Path, kind: CameraKind) -> Result<Vec<GpsPoint>, AppError> {
    let request = GpsRequest {
        path: path.to_string_lossy().into_owned(),
        camera_kind: kind,
    };
    decode_live(&request).map(Decoded::into_points)
}

fn extract_tolerant(path: &Path, kind: CameraKind) -> Result<Vec<GpsPoint>, AppError> {
    match kind {
        CameraKind::WolfBox if is_g930(path) => g930::extract(path),
        CameraKind::WolfBox => shenshu::extract(path),
        CameraKind::Miltona => miltona::extract(path),
        CameraKind::Thinkware => thinkware::extract(path),
        CameraKind::Mai70 => mai70::extract(path),
        CameraKind::Viofo => viofo::extract_video(path),
        CameraKind::Gm => Ok(Vec::new()),
        // Generic fallback: try Wolf Box's decoder as a best-guess since
        // the ShenShu meta-track layout is the only one we know, but log
        // that we're guessing. Often this will just return an empty vec.
        CameraKind::Generic => shenshu::extract(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &str, camera_kind: CameraKind) -> GpsRequest {
        GpsRequest { path: path.into(), camera_kind }
    }

    fn point(lat: f64) -> GpsPoint {
        GpsPoint {
            t_offset_s: 1.25,
            lat,
            lon: 3.0,
            speed_mps: 4.0,
            heading_deg: 5.0,
            altitude_m: 6.0,
            fix_ok: true,
        }
    }

    #[test]
    fn clips_keep_their_order_and_a_failed_one_is_an_error_of_its_own() {
        let requests = [
            request("1", CameraKind::Mai70),
            request("bad", CameraKind::WolfBox),
            request("empty", CameraKind::Thinkware),
            request("2", CameraKind::Generic),
        ];
        let clips = extract_clips_with(&requests, |r| match r.path.as_str() {
            "bad" => Err(AppError::Internal("read failed".into())),
            "empty" => Ok(Decoded::Other(vec![])),
            lat => Ok(Decoded::Other(vec![point(lat.parse().unwrap())])),
        });
        assert_eq!(clips[0].as_ref().unwrap(), &[point(1.0)]);
        assert!(clips[1].as_ref().unwrap_err().to_string().contains("bad"));
        assert!(clips[2].as_ref().unwrap().is_empty());
        assert_eq!(clips[3].as_ref().unwrap(), &[point(2.0)]);
    }

    #[test]
    fn g930_clips_use_their_own_decoder_for_playback_and_saved_routes() {
        let records = [g930::tests::record(4530.0, 1030.0, 36, 90)];
        let clip = mp4_samples::test_support::write_clip(b"meta", &records, 1000);
        let dir = tempfile::tempdir().unwrap();
        for name in ["CH1-20260110-100000.mp4", "CH1-20260110-100000[G].mp4"] {
            let path = dir.path().join(name);
            std::fs::copy(clip.path(), &path).unwrap();
            let live = extract_for_kind(&path, CameraKind::WolfBox).unwrap();
            assert_eq!(live.len(), 1, "{name}");
            let saved = extract_clips(&[request(path.to_str().unwrap(), CameraKind::WolfBox)]);
            assert_eq!(saved[0].as_ref().unwrap(), &live, "{name}");
        }
    }

    #[test]
    fn a_missing_file_is_an_error_for_every_camera() {
        for kind in [CameraKind::Viofo, CameraKind::WolfBox, CameraKind::Mai70] {
            assert!(extract_clips(&[request("missing.mp4", kind)])[0].is_err());
        }
    }
}
