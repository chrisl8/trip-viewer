//! For `scripts/playback-test.py`, in debug builds only: counts what the player
//! reads from `video_server`, and can make those reads as slow as a hard drive.
//!
//! A fast computer hides wasted reads. When a Wolf Box clip made the player hop
//! around in the file (see `hidden_tracks`), nothing looked wrong until someone
//! measured it. The counts show such a fault at any speed, and a slow disk makes
//! it cost as much as it does on a USB hard drive.
//!
//! `TRIPVIEWER_SLOW_DISK=12,100` waits 12 ms for each request, like a drive
//! moving its head, and sends at most 100 MB/s to all cameras together. Limiting
//! the real drive wouldn't work, because Linux keeps files it has read in memory.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

/// Answered with the counts so far, as JSON, by the path of each file.
pub const COUNTS_PATH: &str = "/playback-test/reads";

#[derive(Default, Serialize)]
struct Reads {
    requests: u64,
    bytes: u64,
}

struct SlowDisk {
    jump: Duration,
    bytes_per_s: f64,
}

static READS: Mutex<BTreeMap<String, Reads>> = Mutex::new(BTreeMap::new());
/// When the pretend drive has finished everything asked of it so far.
static BUSY_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
static SLOW_DISK: LazyLock<Option<SlowDisk>> = LazyLock::new(|| {
    let value = std::env::var("TRIPVIEWER_SLOW_DISK").ok()?;
    Some(parse(&value).expect("TRIPVIEWER_SLOW_DISK must look like 12,100"))
});

pub fn counts() -> String {
    let reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
    serde_json::to_string(&*reads).unwrap_or_default()
}

/// The player asked for a part of `file`.
pub fn requested(file: &str) {
    count(file, |reads| reads.requests += 1);
    if let Some(disk) = &*SLOW_DISK {
        wait_for_drive(disk.jump);
    }
}

/// `bytes` of `file` are about to be sent.
pub fn sending(file: &str, bytes: usize) {
    count(file, |reads| reads.bytes += bytes as u64);
    if let Some(disk) = &*SLOW_DISK {
        wait_for_drive(Duration::from_secs_f64(bytes as f64 / disk.bytes_per_s));
    }
}

fn count(file: &str, change: impl FnOnce(&mut Reads)) {
    let mut reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
    change(reads.entry(file.to_string()).or_default());
}

/// There is one drive, so the cameras queue for it.
fn wait_for_drive(work: Duration) {
    let done = {
        let mut busy_until = BUSY_UNTIL.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let done = busy_until.map_or(now, |t| t.max(now)) + work;
        *busy_until = Some(done);
        done
    };
    thread::sleep(done.saturating_duration_since(Instant::now()));
}

fn parse(value: &str) -> Option<SlowDisk> {
    let (ms, mb_per_s) = value.split_once(',')?;
    let mb_per_s: f64 = mb_per_s.parse().ok().filter(|&n: &f64| n.is_finite() && n > 0.0)?;
    Some(SlowDisk {
        jump: Duration::from_millis(ms.parse().ok()?),
        bytes_per_s: mb_per_s * 1e6,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_setting() {
        let disk = parse("12,100").unwrap();
        assert_eq!(disk.jump, Duration::from_millis(12));
        assert_eq!(disk.bytes_per_s, 1e8);
        for bad in ["", "12", "12,", ",100", "12,0", "12,-1", "12,nan", "x,100"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn cameras_share_one_drive() {
        let start = Instant::now();
        let work = Duration::from_millis(20);
        thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| wait_for_drive(work));
            }
        });
        assert!(start.elapsed() >= 3 * work);
    }
}
