//! Reads a trip's GPS clip by clip, handing over each one as it is ready.

use super::{decode_live, viofo, Decoded, GpsRequest};
use crate::error::AppError;
use crate::model::GpsBatchItem;
use serde::Serialize;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use tauri::ipc::Channel;

/// A VIOFO clip's first and last points can still be dropped when a neighbour
/// arrives. From this many points on, the two ends don't affect each other, so
/// the clip is final once both neighbours are known.
const INDEPENDENT_ENDS: usize = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpsProgress {
    /// Clips read so far, which can be ahead of the clips handed over.
    pub done: usize,
    pub total: usize,
    pub items: Vec<GpsBatchItem>,
}

/// The newest read. An older one stops at its next clip.
static CURRENT: AtomicU64 = AtomicU64::new(0);

/// Read the clips' GPS, starting with `requests[first]`. Starting another read
/// stops this one, so an empty `requests` just stops.
#[tauri::command]
pub async fn read_trip_gps(
    requests: Vec<GpsRequest>,
    first: usize,
    on_progress: Channel<GpsProgress>,
) -> Result<(), AppError> {
    let id = CURRENT.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn_blocking(move || {
        read_clips(
            &requests,
            first,
            rayon::current_num_threads(),
            decode_live,
            || CURRENT.load(Ordering::SeqCst) != id,
            |progress| {
                let _ = on_progress.send(progress);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("GPS read stopped: {e}")))
}

/// Stop reading, because the archive is closing.
pub(crate) fn stop() {
    CURRENT.fetch_add(1, Ordering::SeqCst);
}

struct Reading {
    /// `None` until read. A clip that can't be read counts as one without GPS.
    clips: Vec<Option<Decoded>>,
    sent: Vec<bool>,
    done: usize,
}

fn read_clips(
    requests: &[GpsRequest],
    first: usize,
    workers: usize,
    decode: impl Fn(&GpsRequest) -> Result<Decoded, AppError> + Sync,
    cancelled: impl Fn() -> bool + Sync,
    send: impl Fn(GpsProgress) + Sync,
) {
    let total = requests.len();
    let first = first.min(total);
    // What is about to play, then backwards, so the known part of the route
    // stays in one piece.
    let order: Vec<usize> = (first..total).chain((0..first).rev()).collect();
    let next = AtomicUsize::new(0);
    let reading = Mutex::new(Reading {
        clips: (0..total).map(|_| None).collect(),
        sent: vec![false; total],
        done: 0,
    });

    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, total.max(1)) {
            scope.spawn(|| {
                while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if cancelled() {
                        return;
                    }
                    let clip = decode(&requests[i]).unwrap_or_else(|e| {
                        eprintln!("[gps] read failed for {}: {e}", requests[i].path);
                        Decoded::Other(vec![])
                    });
                    let Ok(mut reading) = reading.lock() else { return };
                    reading.clips[i] = Some(clip);
                    reading.done += 1;
                    let mut items = Vec::new();
                    for j in i.saturating_sub(1)..=(i + 1).min(total - 1) {
                        if !reading.sent[j] {
                            if let Some(item) = finished(requests, &reading.clips, j) {
                                reading.sent[j] = true;
                                items.push(item);
                            }
                        }
                    }
                    send(GpsProgress { done: reading.done, total, items });
                }
            });
        }
    });

    let Ok(reading) = reading.into_inner() else { return };
    if cancelled() || reading.done < total || reading.sent.iter().all(|s| *s) {
        return;
    }
    // The rest needs the whole trip, checked in order.
    let mut clips: Vec<Decoded> = reading.clips.into_iter().flatten().collect();
    super::validate_boundaries(requests, &mut clips);
    let items = clips
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !reading.sent[*i])
        .map(|(i, clip)| item(&requests[i], clip))
        .collect();
    send(GpsProgress { done: total, total, items });
}

fn item(request: &GpsRequest, clip: Decoded) -> GpsBatchItem {
    GpsBatchItem {
        file_path: request.path.clone(),
        points: clip.into_points(),
    }
}

/// Clip `i`, if nothing still to be read can change it.
fn finished(
    requests: &[GpsRequest],
    clips: &[Option<Decoded>],
    i: usize,
) -> Option<GpsBatchItem> {
    let mut clip = clips[i].clone()?;
    if let Decoded::Viofo(own) = &mut clip {
        let mut beside = [i.checked_sub(1), Some(i + 1).filter(|n| *n < clips.len())].map(
            |n| match n {
                Some(n) => clips[n].clone().map(|c| match c {
                    Decoded::Viofo(points) => points,
                    Decoded::Other(_) => vec![],
                }),
                None => Some(vec![]),
            },
        );
        let [Some(before), Some(after)] = &mut beside else {
            return None;
        };
        if [&*own, &*before, &*after]
            .iter()
            .any(|p| (1..INDEPENDENT_ENDS).contains(&p.len()))
        {
            return None;
        }
        if !before.is_empty() {
            viofo::validate_boundary(&requests[i - 1].path, before, &requests[i].path, own);
        }
        if !after.is_empty() {
            viofo::validate_boundary(&requests[i].path, own, &requests[i + 1].path, after);
        }
    }
    Some(item(&requests[i], clip))
}

#[cfg(test)]
mod tests {
    use super::super::viofo::TimedGpsPoint;
    use super::*;
    use crate::model::GpsPoint;
    use crate::scan::naming::CameraKind;
    use chrono::DateTime;

    fn requests(count: usize, camera_kind: CameraKind) -> Vec<GpsRequest> {
        (0..count)
            .map(|i| GpsRequest { path: i.to_string(), camera_kind })
            .collect()
    }

    fn index(request: &GpsRequest) -> usize {
        request.path.parse().unwrap()
    }

    fn point(t: f64, lat: f64) -> GpsPoint {
        GpsPoint {
            t_offset_s: t,
            lat,
            lon: 10.0,
            speed_mps: 11.1,
            heading_deg: 0.0,
            altitude_m: 0.0,
            fix_ok: true,
        }
    }

    fn collect(
        requests: &[GpsRequest],
        first: usize,
        workers: usize,
        decode: impl Fn(&GpsRequest) -> Result<Decoded, AppError> + Sync,
    ) -> Vec<GpsProgress> {
        let sent = Mutex::new(Vec::new());
        read_clips(requests, first, workers, decode, || false, |p| sent.lock().unwrap().push(p));
        sent.into_inner().unwrap()
    }

    #[test]
    fn starts_with_the_clip_on_screen_and_survives_a_bad_one() {
        let sent = collect(&requests(5, CameraKind::WolfBox), 2, 1, |r| {
            if index(r) == 3 {
                return Err(AppError::Internal("damaged".into()));
            }
            Ok(Decoded::Other(vec![point(0.0, 1.0)]))
        });
        let order: Vec<&str> = sent.iter().map(|p| p.items[0].file_path.as_str()).collect();
        assert_eq!(order, ["2", "3", "4", "1", "0"]);
        assert_eq!(sent.iter().map(|p| p.done).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
        assert!(sent[1].items[0].points.is_empty());
        assert_eq!(sent[2].items[0].points.len(), 1);
    }

    #[test]
    fn stops_when_another_read_starts() {
        let read = AtomicUsize::new(0);
        read_clips(
            &requests(50, CameraKind::WolfBox),
            0,
            1,
            |_| {
                read.fetch_add(1, Ordering::SeqCst);
                Ok(Decoded::Other(vec![]))
            },
            || read.load(Ordering::SeqCst) >= 3,
            |_| {},
        );
        assert_eq!(read.load(Ordering::SeqCst), 3);
    }

    /// Whatever order clips arrive in, the points must be those of the
    /// in-order check that saved routes go through.
    #[test]
    fn viofo_clips_match_the_in_order_check() {
        // Clip lengths, including ones too short to settle early. Every clip
        // after the first starts with a point far off the route.
        for lengths in [vec![20; 6], vec![20, 2, 20, 3, 1, 20], vec![3, 3, 3], vec![20, 0, 20]] {
            let clip = |i: usize| -> Vec<TimedGpsPoint> {
                (0..lengths[i])
                    .map(|n| {
                        let t = (i * 60 + n + 60 - lengths[i]) as i64;
                        let stray = if i > 0 && n == 0 { 5.0 } else { 0.0 };
                        TimedGpsPoint {
                            utc: DateTime::from_timestamp(1_790_000_000 + t, 0).unwrap().naive_utc(),
                            point: point(n as f64, 45.0 + t as f64 * 1e-4 + stray),
                        }
                    })
                    .collect()
            };
            let requests = requests(lengths.len(), CameraKind::Viofo);
            let mut whole: Vec<Decoded> =
                (0..lengths.len()).map(|i| Decoded::Viofo(clip(i))).collect();
            super::super::validate_boundaries(&requests, &mut whole);
            let expected: Vec<Vec<GpsPoint>> =
                whole.into_iter().map(Decoded::into_points).collect();

            for (first, workers) in [(0, 1), (2, 1), (1, 4)] {
                let sent = collect(&requests, first, workers, |r| Ok(Decoded::Viofo(clip(index(r)))));
                let mut got = vec![None; lengths.len()];
                for item in sent.into_iter().flat_map(|p| p.items) {
                    let i: usize = item.file_path.parse().unwrap();
                    assert!(got[i].replace(item.points).is_none(), "clip {i} sent twice");
                }
                let got: Vec<_> = got.into_iter().map(|g| g.expect("every clip sent")).collect();
                assert_eq!(got, expected, "{lengths:?} from {first} with {workers}");
            }
        }
    }
}
