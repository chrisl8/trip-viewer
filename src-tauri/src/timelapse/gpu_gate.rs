//! Holds GPU encodes back while the GPU is short of free memory.
//!
//! Other processes (including our own webview's video decoders) share
//! VRAM with ffmpeg. Without this gate, running out fails every job left
//! in the batch within seconds each. Instead, each GPU ffmpeg launch
//! waits for headroom first, and one that still runs out of memory is
//! retried once memory frees up.

use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use crate::error::AppError;
use crate::timelapse::ffmpeg::ffmpeg_command;
use crate::timelapse::CancelFlag;

/// Free VRAM required before launching an encode. A 4K HEVC decode +
/// scale_cuda + NVENC p5 job was measured at 780 MiB peak (RTX 3080 Ti).
const REQUIRED_FREE_MIB: u64 = 1200;

/// Launches of one ffmpeg command before an out-of-memory error is
/// accepted as a real failure. Time spent waiting for headroom doesn't
/// count, so only a job that fails despite apparent headroom gets here.
const MAX_ATTEMPTS: u32 = 5;

const POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuMemory {
    pub free_mib: u64,
    pub total_mib: u64,
}

impl GpuMemory {
    /// Capped at half the card so small GPUs can't be locked out by a
    /// requirement they could never meet.
    fn required_mib(&self) -> u64 {
        REQUIRED_FREE_MIB.min(self.total_mib / 2)
    }

    fn is_low(&self) -> bool {
        self.free_mib < self.required_mib()
    }
}

/// Outcome of a single ffmpeg launch.
#[derive(Debug)]
pub enum RunError {
    /// ffmpeg exited non-zero. `stderr` is the full captured tail;
    /// `error` holds the shortened, user-facing version.
    Exit { error: AppError, stderr: String },
    /// Cancelled, or ffmpeg couldn't be run at all. Never retried.
    Other(AppError),
}

impl From<RunError> for AppError {
    fn from(e: RunError) -> Self {
        match e {
            RunError::Exit { error, .. } | RunError::Other(error) => error,
        }
    }
}

impl RunError {
    /// The GPU works but is full right now, so waiting would help.
    pub fn is_gpu_busy(&self) -> bool {
        match self {
            RunError::Exit { stderr, .. } => is_out_of_memory(stderr, query_gpu_memory()),
            RunError::Other(_) => false,
        }
    }
}

type Probe<'a> = Box<dyn Fn() -> Option<GpuMemory> + Sync + 'a>;
type Notify<'a> = Box<dyn Fn(bool) + Sync + 'a>;

pub struct GpuGate<'a> {
    probe: Probe<'a>,
    /// Called with `true` when the first worker starts waiting and
    /// `false` when the last one stops.
    notify: Notify<'a>,
    waiting: Mutex<usize>,
    poll: Duration,
}

impl<'a> GpuGate<'a> {
    pub fn new(notify: impl Fn(bool) + Sync + 'a) -> Self {
        Self {
            probe: Box::new(query_gpu_memory),
            notify: Box::new(notify),
            waiting: Mutex::new(0),
            poll: POLL_INTERVAL,
        }
    }

    /// Run `launch` once there is headroom, relaunching it if it runs
    /// out of GPU memory anyway.
    pub fn run(
        &self,
        cancel: &CancelFlag,
        mut launch: impl FnMut() -> Result<(), RunError>,
    ) -> Result<(), AppError> {
        let mut attempt = 1;
        loop {
            self.wait_for_headroom(cancel)?;
            let (error, stderr) = match launch() {
                Ok(()) => return Ok(()),
                Err(RunError::Exit { error, stderr }) => (error, stderr),
                Err(RunError::Other(e)) => return Err(e),
            };
            if attempt >= MAX_ATTEMPTS || !is_out_of_memory(&stderr, (self.probe)()) {
                return Err(error);
            }
            eprintln!(
                "[timelapse] GPU out of memory (attempt {attempt}/{MAX_ATTEMPTS}), will retry: {error}"
            );
            // Always back off: the pressure may come from a sibling
            // encode that has already released its memory.
            let _waiting = WaitGuard::new(self);
            sleep_cancellable(self.poll * attempt, cancel)?;
            attempt += 1;
        }
    }

    fn wait_for_headroom(&self, cancel: &CancelFlag) -> Result<(), AppError> {
        let mut waiting = None;
        // No reading (no nvidia-smi) means we can't gate; go ahead and
        // rely on the retry path.
        while let Some(mem) = (self.probe)().filter(GpuMemory::is_low) {
            if waiting.is_none() {
                eprintln!(
                    "[timelapse] waiting for GPU memory: {} MiB free, need {} MiB",
                    mem.free_mib,
                    mem.required_mib()
                );
                waiting = Some(WaitGuard::new(self));
            }
            sleep_cancellable(self.poll, cancel)?;
        }
        Ok(())
    }

    fn adjust_waiting(&self, enter: bool) {
        // Notify under the lock so workers can't deliver out of order.
        let mut count = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if enter {
            *count += 1;
            if *count == 1 {
                (self.notify)(true);
            }
        } else {
            *count -= 1;
            if *count == 0 {
                (self.notify)(false);
            }
        }
    }
}

struct WaitGuard<'g, 'a>(&'g GpuGate<'a>);

impl<'g, 'a> WaitGuard<'g, 'a> {
    fn new(gate: &'g GpuGate<'a>) -> Self {
        gate.adjust_waiting(true);
        Self(gate)
    }
}

impl Drop for WaitGuard<'_, '_> {
    fn drop(&mut self) {
        self.0.adjust_waiting(false);
    }
}

/// The error string is matched by the worker to recognize a cancel; see
/// `ffmpeg::run_ffmpeg_with_cancel`.
fn sleep_cancellable(total: Duration, cancel: &CancelFlag) -> Result<(), AppError> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::Internal("cancelled".into()));
        }
        let left = total.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(Duration::from_millis(250)));
    }
}

/// CUDA names the problem outright. Other stages only report a side
/// effect: NVENC fails to open, or NVDEC falls back to software and the
/// CUDA filter graph rejects its frames. Those have other causes too, so
/// they only count when memory is actually low.
fn is_out_of_memory(stderr: &str, mem: Option<GpuMemory>) -> bool {
    const DEFINITE: [&str; 2] = ["CUDA_ERROR_OUT_OF_MEMORY", "out of memory"];
    const SUSPECT: [&str; 4] = [
        "Cannot allocate memory",
        "dst: cuda",
        "Error while opening encoder",
        "Could not open encoder",
    ];
    let has = |markers: &[&str]| markers.iter().any(|m| stderr.contains(m));
    has(&DEFINITE) || (has(&SUSPECT) && mem.is_some_and(|m| m.is_low()))
}

/// Reads the first GPU, matching `concurrency::probe_nvidia_gpu_name`.
fn query_gpu_memory() -> Option<GpuMemory> {
    let out = ffmpeg_command("nvidia-smi")
        .args(["--query-gpu=memory.free,memory.total", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_gpu_memory(&String::from_utf8_lossy(&out.stdout))
}

fn parse_gpu_memory(text: &str) -> Option<GpuMemory> {
    let (free, total) = text.lines().next()?.split_once(',')?;
    Some(GpuMemory {
        free_mib: free.trim().parse().ok()?,
        total_mib: total.trim().parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::Arc;

    const LOW: Option<GpuMemory> = Some(GpuMemory { free_mib: 549, total_mib: 12288 });
    const OK: Option<GpuMemory> = Some(GpuMemory { free_mib: 9000, total_mib: 12288 });

    fn flag() -> CancelFlag {
        Arc::new(AtomicBool::new(false))
    }

    fn gate<'a>(
        probe: impl Fn() -> Option<GpuMemory> + Sync + 'a,
        notify: impl Fn(bool) + Sync + 'a,
    ) -> GpuGate<'a> {
        GpuGate {
            probe: Box::new(probe),
            notify: Box::new(notify),
            waiting: Mutex::new(0),
            poll: Duration::from_millis(1),
        }
    }

    fn exit(stderr: &str) -> Result<(), RunError> {
        Err(RunError::Exit {
            error: AppError::Internal("ffmpeg exited".into()),
            stderr: stderr.into(),
        })
    }

    #[test]
    fn waits_for_headroom_before_launching() {
        let probes = AtomicUsize::new(0);
        let events = Mutex::new(Vec::new());
        let g = gate(
            || if probes.fetch_add(1, Ordering::Relaxed) < 3 { LOW } else { OK },
            |w| events.lock().unwrap().push(w),
        );
        let mut launches = 0;
        g.run(&flag(), || {
            assert_eq!(probes.load(Ordering::Relaxed), 4);
            launches += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(launches, 1);
        assert_eq!(*events.lock().unwrap(), vec![true, false]);
    }

    #[test]
    fn retries_out_of_memory_then_succeeds() {
        let g = gate(|| OK, |_| {});
        let mut launches = 0;
        g.run(&flag(), || {
            launches += 1;
            if launches < 3 { exit("CUDA_ERROR_OUT_OF_MEMORY") } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(launches, 3);
    }

    #[test]
    fn gives_up_when_memory_errors_persist() {
        let g = gate(|| None, |_| {});
        let mut launches = 0;
        let r = g.run(&flag(), || {
            launches += 1;
            exit("CUDA_ERROR_OUT_OF_MEMORY")
        });
        assert!(r.is_err());
        assert_eq!(launches, MAX_ATTEMPTS);
    }

    #[test]
    fn other_failures_are_not_retried() {
        let g = gate(|| OK, |_| {});
        let mut launches = 0;
        let r = g.run(&flag(), || {
            launches += 1;
            exit("Error muxing a packet: No space left on device")
        });
        assert!(r.is_err());
        assert_eq!(launches, 1);
    }

    #[test]
    fn cancel_ends_the_wait_and_clears_the_notice() {
        let cancel = flag();
        let events = Mutex::new(Vec::new());
        let g = gate(
            || LOW,
            |w| {
                events.lock().unwrap().push(w);
                cancel.store(true, Ordering::Relaxed);
            },
        );
        let r = g.run(&cancel, || panic!("must not launch without headroom"));
        assert!(matches!(r, Err(AppError::Internal(m)) if m == "cancelled"));
        assert_eq!(*events.lock().unwrap(), vec![true, false]);
    }

    #[test]
    fn ambiguous_errors_count_only_when_memory_is_low() {
        let msg = "src: yuv420p\n dst: cuda\nError reinitializing filters!";
        assert!(is_out_of_memory(msg, LOW));
        assert!(!is_out_of_memory(msg, OK));
        assert!(!is_out_of_memory(msg, None));
        assert!(!is_out_of_memory("No space left on device", LOW));
    }

    #[test]
    fn small_cards_are_not_locked_out() {
        assert!(!GpuMemory { free_mib: 1100, total_mib: 2048 }.is_low());
    }

    #[test]
    fn parses_nvidia_smi_output() {
        assert_eq!(parse_gpu_memory("549, 12288\n9, 10\n"), LOW);
        assert_eq!(parse_gpu_memory("[N/A], [N/A]\n"), None);
        assert_eq!(parse_gpu_memory(""), None);
    }
}
