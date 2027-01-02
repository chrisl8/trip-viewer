import { seekVideo, watchForRestart } from "../utils/videoLifecycle";
import { useStore } from "../state/store";
import { type CurveSegment, coverageAt, fileToConcat } from "../utils/speedCurve";
import { logPlayback, noteClock, resetClock } from "./playbackLog";

// How often to re-evaluate coverage gaps. Gaps are seconds-to-minutes
// long, so a coarse cadence is plenty — and crucially this runs on a
// timer, not `requestVideoFrameCallback`, because rVFC does not fire
// under the GStreamer playback pipeline on WebKitGTK (see the rVFC note
// below). A ~150 ms slip entering/leaving a gap is hidden by the black
// overlay and imperceptible given we don't drift-correct on WebKit.
const GAP_CHECK_INTERVAL_MS = 150;

const HARD_RESYNC_S = 0.15;
const SOFT_CORRECT_S = 0.04;
const SOFT_BIAS = 0.05;

// WebKit-based <video> pipelines (WebKitGTK + GStreamer on Linux,
// WKWebView + AVFoundation/Video Toolbox on macOS) implement any
// `currentTime=` assignment as a full pipeline flush + re-decode — far
// heavier than Chromium/Blink's frame-level scrub. Running our Chromium-
// tuned drift correction on these platforms causes a thrash loop: the
// slave never catches up inside HARD_RESYNC_S, so every tick re-flushes
// the pipeline, which starves the compositor (observed as a full GPU
// hang on AMD Vega 11 / VCN 1.0 under Linux, and as primary-view freezes
// with secondary-channel glitching on an M4 Mac mini).
//
// On these platforms we leave slaves free-running at the same
// playbackRate. All three channels come from the same firmware, same
// clock, same fps, so passive drift is in the microseconds-per-second
// range — imperceptible for dashcam playback. The drift HUD still
// reports live drift so we can confirm this empirically. Seeks and
// speed changes, which are one-shot and affect all three equally, are
// kept.
const SKIP_DRIFT_CORRECTION =
  typeof navigator !== "undefined" &&
  // WebKitGTK + GStreamer (Linux)
  ((navigator.userAgent.includes("Linux") &&
    !navigator.userAgent.includes("Android")) ||
    // WKWebView + AVFoundation (macOS)
    navigator.userAgent.includes("Mac OS X"));

// Stall watchdog. On the same WebKit-based pipelines that need
// SKIP_DRIFT_CORRECTION, a `play()` Promise can resolve before the
// decoder produces any frames past the first: the element reads
// `paused=false`, `readyState>=2`, and the UI shows the Pause button,
// but `currentTime` never advances. rVFC and `timeupdate` both go
// silent in that state — there is no event to react to — so we have
// to poll. Every WATCHDOG_INTERVAL_MS we sample each video's
// currentTime; if a video shows no progress for WATCHDOG_STALL_MS
// while not paused/ended, we kick it with pause()→play(), which
// forces GStreamer / AVFoundation to flush and reinit the pipeline.
// This mirrors the manual "pause then play again" workaround users
// hit on Linux.
const WATCHDOG_INTERVAL_MS = 500;
const WATCHDOG_STALL_MS = 1500;
const WATCHDOG_COOLDOWN_MS = 1500;
// Nothing else corrects playback while the master restarts. If that takes longer
// than this, it may never finish, so everything goes on without it.
const MAX_RESTART_MS = 5000;
const ENABLE_STALL_WATCHDOG = SKIP_DRIFT_CORRECTION;
// The master's play() can take seconds to finish, or never do, although it
// plays. Nothing corrects playback until it has started, so it counts as started
// once it has moved this far. One that doesn't move gets longer, because a slow
// computer needs that and a restart would set it back.
const STARTED_AFTER_S = 0.2;
const MAX_START_MS = 15000;

// Coarse drift re-anchor for the same WebKit-based pipelines that need
// SKIP_DRIFT_CORRECTION. The per-frame correction in start()'s tick is
// disabled there because a `currentTime=` is a full pipeline flush, and
// per-frame seeks thrash the compositor. But *no* correction lets a long
// single-file tier accumulate unbounded drift: slaves free-run with no
// segment boundary to re-anchor them, and every watchdog kick (pause→
// play, no seek) bakes in a fixed offset that nothing ever removes —
// observed as channels drifting *minutes* apart over a multi-hour
// timelapse. So on a slow timer we re-anchor any slave that has drifted
// past REANCHOR_DRIFT_S back to its correct file-time, and resume any
// that should be playing but isn't (e.g. a slave whose play() rejected at
// start). The coarse cadence, large threshold, and per-slave cooldown
// keep this from re-creating the flush-thrash loop the per-frame path
// caused. REANCHOR_DRIFT_S is the main tuning knob — verify with the
// drift HUD and tighten if visible offset is still too large.
const REANCHOR_INTERVAL_MS = 1000;
const REANCHOR_DRIFT_S = 0.5;
const REANCHOR_COOLDOWN_MS = 2000;
const ENABLE_DRIFT_REANCHOR = SKIP_DRIFT_CORRECTION;

// On the same platforms, moving a camera that plays can take 10 s or more,
// while pausing and playing it again costs nothing. So a jump stops them all
// first, and a camera that got ahead because the master stopped for data is
// held until the master has caught up. Only one that is too far ahead is moved.
const HOLD_AHEAD_S = 0.25;
const MAX_HOLD_AHEAD_S = 5;
const HOLD_CHECK_MS = 100;
// For the same reason, the others wait for a camera that fell a little behind,
// usually because it ran out of data. Moving it makes it run out again. If it
// hasn't caught up after this long, it is moved.
const MAX_WAIT_BEHIND_S = 3;
const MAX_WAIT_MS = 5000;
// How long Play and jumps wait for a seek. Without the master nothing can play,
// so giving up on it shows an error. It took 5 s on a slow computer.
const MAX_SEEK_MS = 5000;
const MAX_MASTER_SEEK_MS = 15000;
/** Close enough to go on. Starting takes a moment too. */
const CAUGHT_UP_S = 0.05;

// Clips of one moment differ in length, by up to a second or by a lot when one
// was cut off. play() on a video at its end starts it again from 0:00, so a
// slave whose footage has run out must be left on its last frame. A seek past
// the end can land a frame short of it.
const END_MARGIN_S = 0.1;

// WebKitGTK can start a video over at 0:00 if it ends before WebKitGTK has
// noticed that it is playing. With less than this left, playing it isn't worth
// that, so it counts as played.
const MIN_LEFT_S = 0.5;

function isPastEnd(v: HTMLVideoElement, t: number): boolean {
  return Number.isFinite(v.duration) && t >= v.duration - END_MARGIN_S;
}

interface WatchdogEntry {
  /** Last sampled `currentTime` for this video. */
  lastTime: number;
  /** `performance.now()` of the most recent sample where `currentTime`
   *  actually differed from the previous sample. Compared against the
   *  current tick's `now()` to compute how long the video has been
   *  stuck on the same frame. */
  lastChangedAt: number;
  /** `performance.now()` of the most recent kick. Prevents a continuous
   *  storm of kicks while the pipeline takes a moment to recover. */
  lastKickAt: number;
}

export class SyncEngine {
  private master: HTMLVideoElement;
  private slaves: HTMLVideoElement[];
  private slaveLabels: string[];
  private disposed = false;
  private pauseIntentional = false;
  // Invalidate async starts when Pause, disposal or a newer Play takes over.
  private transportGeneration = 0;
  private startPending = false;
  // Where and when the master was asked to play, while that is pending.
  private startedFrom: { time: number; at: number } | null = null;
  private pendingSeeks = new Set<() => void>();
  private cleanups: Array<() => void> = [];
  private watchdogState: WeakMap<HTMLVideoElement, WatchdogEntry> =
    new WeakMap();
  // Coverage curves for tiered playback. `masterCurve` maps the master's
  // file-time → concat-time (the trip clock); each `slaveCurves[i]` maps
  // concat-time → that slave's coverage. Null in Original mode / for
  // full-coverage channels (no gaps to handle).
  private masterCurve: CurveSegment[] | null;
  private slaveCurves: (CurveSegment[] | null)[];
  // Per-slave: does this channel have coverage gaps (camera off for part
  // of the trip)? A gappy channel's file is gap-closed and SHORTER than
  // the master's, so it lives on a different file-time axis — the
  // `slave.currentTime = masterT` drift correction is invalid for it and
  // must be skipped; it stays synced via free-run + gap hold/resume.
  private slaveGappy: boolean[];
  // Slaves WE paused for a coverage gap — so global pause/play and gap
  // hold/resume don't fight over the same element.
  private gapPaused: Set<HTMLVideoElement> = new Set();
  // Slaves that wait for the master to catch up (see HOLD_AHEAD_S).
  private held: Set<HTMLVideoElement> = new Set();
  // Since when the master waits for slaves that fell behind. Those aren't held.
  private waitingSince: number | null = null;
  // Per-slave "currently inside a coverage gap" state, so the gap loop
  // can act only on covered↔gap *transitions* (re-anchor + pause/resume)
  // and otherwise leave a covered slave free-running — no per-tick seeks,
  // which would thrash the WebKitGTK pipeline.
  private slaveInGap: boolean[];

  /** Total concat-seconds a curve covers (sum of segment spans). A
   *  full-coverage channel covers the whole trip; a gappy one covers
   *  less. */
  private static concatSpan(curve: CurveSegment[] | null): number {
    if (!curve) return 0;
    return curve.reduce((sum, s) => sum + (s.concatEnd - s.concatStart), 0);
  }

  constructor(
    master: HTMLVideoElement,
    slaves: HTMLVideoElement[],
    slaveLabels: string[] = [],
    masterCurve: CurveSegment[] | null = null,
    slaveCurves: (CurveSegment[] | null)[] = [],
    private masterLabel = "First camera",
  ) {
    this.master = master;
    this.slaves = slaves;
    // Pad/truncate labels to match slaves length so lookups are safe.
    this.slaveLabels = slaves.map((_, i) => slaveLabels[i] ?? `Slave ${i + 1}`);
    this.masterCurve = masterCurve;
    this.slaveCurves = slaves.map((_, i) => slaveCurves[i] ?? null);
    const masterSpan = SyncEngine.concatSpan(masterCurve);
    this.slaveGappy = this.slaves.map((_, i) => {
      const c = this.slaveCurves[i];
      if (!c || c.length === 0) return false;
      return SyncEngine.concatSpan(c) < masterSpan - 1.0;
    });
    this.slaveInGap = this.slaves.map(() => false);
    resetClock();
    this.attachPauseGuard();
    this.attachTimeUpdate();
    this.attachStallWatchdog();
    this.attachSlaveReconciler();
    this.attachHoldCheck();
    this.attachGapCheck();
    this.attachRestartCheck();
  }

  start(): void {
    const speed = useStore.getState().speed;
    this.master.playbackRate = speed;
    this.slaves.forEach((s) => (s.playbackRate = speed));

    const tick: VideoFrameRequestCallback = (_now, meta) => {
      if (this.disposed) return;
      if (this.pauseIntentional || this.master.seeking) {
        this.master.requestVideoFrameCallback(tick);
        return;
      }

      const masterT = meta.mediaTime;
      const store = useStore.getState();
      noteClock(masterT, "frame");
      store.setCurrentTime(masterT);
      const speed = store.speed;

      const drifts: { label: string; driftMs: number }[] = [];
      for (let i = 0; i < this.slaves.length; i++) {
        const slave = this.slaves[i];
        if (slave.readyState < 2) continue;
        // Gappy slaves live on a different (shorter) file-time axis than
        // the master, so `currentTime = masterT` would be wrong. They're
        // kept in sync by free-run + the gap-check hold/resume instead.
        if (this.slaveGappy[i]) continue;
        if (this.isFinished(slave, masterT)) continue;
        const drift = slave.currentTime - masterT;
        drifts.push({
          label: this.slaveLabels[i],
          driftMs: Math.round(drift * 1000),
        });

        // On WebKit-based pipelines we deliberately do NOT correct drift
        // — see SKIP_DRIFT_CORRECTION comment at the top of the file. We
        // only record the reading so the drift HUD remains useful.
        if (SKIP_DRIFT_CORRECTION) continue;

        const absDrift = Math.abs(drift);
        if (absDrift > HARD_RESYNC_S) {
          seekVideo(slave, masterT);
          slave.playbackRate = speed;
        } else if (absDrift > SOFT_CORRECT_S) {
          const bias = drift > 0 ? 1 - SOFT_BIAS : 1 + SOFT_BIAS;
          slave.playbackRate = speed * bias;
        } else if (slave.playbackRate !== speed) {
          slave.playbackRate = speed;
        }
      }

      if (store.showDriftHud) {
        store.setDrift(drifts);
      }

      this.master.requestVideoFrameCallback(tick);
    };

    this.master.requestVideoFrameCallback(tick);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    ++this.transportGeneration;
    this.startPending = false;
    this.pauseIntentional = true;
    for (const finish of this.pendingSeeks) finish();
    for (const fn of this.cleanups) fn();
    this.cleanups = [];
    this.master.pause();
    this.slaves.forEach((s) => s.pause());
    // Drop any gap overlays this engine set so a stale black panel
    // doesn't linger after teardown / before the next engine paints.
    const store = useStore.getState();
    for (const label of this.slaveLabels) store.setChannelGapped(label, false);
    this.gapPaused.clear();
    this.held.clear();
    this.waitingSince = null;
  }

  private hold(slave: HTMLVideoElement): void {
    this.held.add(slave);
    slave.pause();
  }

  private moveSlave(i: number, target: number): void {
    const slave = this.slaves[i];
    logPlayback(
      `Moved ${this.slaveLabels[i]} from ${slave.currentTime.toFixed(2)} ` +
        `to ${target.toFixed(2)} to match ${this.masterLabel}`,
    );
    seekVideo(slave, target);
  }

  private attachHoldCheck(): void {
    if (!ENABLE_DRIFT_REANCHOR) return;
    const check = () => this.releaseHeld();
    const handle = setInterval(check, HOLD_CHECK_MS);
    this.master.addEventListener("seeked", check);
    this.cleanups.push(() => {
      clearInterval(handle);
      this.master.removeEventListener("seeked", check);
    });
  }

  private behind(i: number): number {
    return this.slaveTime(i, this.master.currentTime) - this.slaves[i].currentTime;
  }

  /** Stops the master until the slaves that are behind have caught up. */
  private waitForSlaves(): void {
    this.waitingSince = performance.now();
    this.master.pause();
    this.checkWaiting(this.waitingSince);
  }

  /** Returns whether it is over. */
  private checkWaiting(since: number): boolean {
    const late: number[] = [];
    this.slaves.forEach((slave, i) => {
      if (this.slaveInGap[i] || slave.paused || this.held.has(slave)) return;
      if (this.behind(i) > CAUGHT_UP_S) late.push(i);
      else this.hold(slave);
    });
    const waited = performance.now() - since;
    if (late.length > 0 && waited < MAX_WAIT_MS) return false;
    logPlayback(`Waited ${Math.round(waited)} ms for the other cameras`);
    for (const i of late) {
      if (this.behind(i) > REANCHOR_DRIFT_S) {
        this.moveSlave(i, this.slaveTime(i, this.master.currentTime));
      }
    }
    this.waitingSince = null;
    // play() starts everything over, and reports what is wrong.
    this.master.play().catch(() => {
      if (!this.disposed && !this.pauseIntentional) void this.play();
    });
    return true;
  }

  /** Plays the held slaves that the master has caught up with. */
  private releaseHeld(): void {
    if (this.disposed || this.pauseIntentional || this.master.seeking) return;
    if (this.waitingSince !== null && !this.checkWaiting(this.waitingSince)) return;
    this.slaves.forEach((slave, i) => {
      if (!this.held.has(slave)) return;
      const target = this.slaveTime(i, this.master.currentTime);
      const ahead = slave.currentTime - target;
      if (ahead > CAUGHT_UP_S && ahead <= MAX_HOLD_AHEAD_S) return;
      this.held.delete(slave);
      // If it is somewhere else entirely, the reconciler moves it.
      if (!this.slaveInGap[i]) this.resumeSlave(slave, target);
    });
  }

  // Coverage-gap handling for tiered playback. On a timer (NOT rVFC —
  // dead under GStreamer playback on WebKitGTK), map the master's
  // file-time to concat-time, then for each slave with a curve decide
  // whether it has footage there: if not, hold it (pause + black
  // overlay); if so, resume a slave we held. No-op when there are no
  // slave curves (Original mode / all channels full-coverage).
  private attachGapCheck(): void {
    const masterCurve = this.masterCurve;
    if (!masterCurve || masterCurve.length === 0) return;
    if (!this.slaveCurves.some((c) => c && c.length > 0)) return;

    const tick = () => {
      if (this.disposed || this.pauseIntentional || this.master.seeking) return;
      if (this.master.readyState < 1) return;
      const concatT = fileToConcat(this.master.currentTime, masterCurve);
      const store = useStore.getState();
      const playing = store.isPlaying;
      for (let i = 0; i < this.slaves.length; i++) {
        const curve = this.slaveCurves[i];
        if (!curve || curve.length === 0) continue; // no curve → shares master axis
        const cov = coverageAt(concatT, curve);
        // Act only on transitions. Steady covered → free-run (no seek);
        // steady gap → stay held.
        if (!cov.covered && !this.slaveInGap[i]) {
          this.enterGap(i, cov.fileTime);
        } else if (cov.covered && this.slaveInGap[i]) {
          this.exitGap(i, cov.fileTime, playing);
        }
      }
    };

    const handle = setInterval(tick, GAP_CHECK_INTERVAL_MS);
    this.cleanups.push(() => clearInterval(handle));
    tick(); // paint the opening frame's coverage immediately
  }

  /** A slave entered a coverage gap. Snap it back to its last covered
   *  frame (`fileTime` is the gap's leading edge per `coverageAt`),
   *  undoing any overshoot the free-running element accumulated since
   *  the boundary, then pause + black-overlay. */
  private enterGap(i: number, fileTime: number): void {
    const slave = this.slaves[i];
    this.slaveInGap[i] = true;
    this.held.delete(slave);
    logPlayback(`${this.slaveLabels[i]} has no footage from here`);
    if (Number.isFinite(fileTime)) seekVideo(slave, fileTime);
    this.gapPaused.add(slave);
    try {
      slave.pause();
    } catch {
      /* best-effort */
    }
    useStore.getState().setChannelGapped(this.slaveLabels[i], true);
  }

  /** A slave left a coverage gap. Re-anchor to its own file-time for
   *  this concat moment (the gap-closed file's next frame), then resume
   *  if globally playing. The one seek per boundary is masked by the
   *  black→video transition; steady covered playback never seeks. */
  private exitGap(i: number, fileTime: number, playing: boolean): void {
    const slave = this.slaves[i];
    this.slaveInGap[i] = false;
    logPlayback(`${this.slaveLabels[i]} has footage again`);
    this.gapPaused.delete(slave);
    if (Number.isFinite(fileTime)) seekVideo(slave, fileTime);
    useStore.getState().setChannelGapped(this.slaveLabels[i], false);
    if (playing && slave.paused) this.resumeSlave(slave, fileTime);
  }

  /** Play a slave from where it is, unless its footage has run out at `t`,
   *  the position in its own file that matches the master's. */
  private resumeSlave(slave: HTMLVideoElement, t: number): void {
    if (isPastEnd(slave, t)) return;
    // It ran slightly ahead and ended: without a seek it would start at 0:00.
    if (isPastEnd(slave, slave.currentTime)) seekVideo(slave, t);
    slave.play().catch(() => {});
  }

  /** Out of footage at `t`, and already on its last frame. If it isn't there,
   *  it still needs a seek: WebKitGTK sometimes restarts a video at 0:00 by
   *  itself when it is played near its end. */
  private isFinished(slave: HTMLVideoElement, t: number): boolean {
    return isPastEnd(slave, t) && isPastEnd(slave, slave.currentTime);
  }

  /** Where slave `i` should be in its own file when the master is at
   *  `masterT`. In a coverage gap, that is the edge of the gap. */
  private slaveTime(i: number, masterT: number): number {
    const curve = this.slaveCurves[i];
    if (!curve?.length || !this.masterCurve?.length) return masterT;
    const { fileTime } = coverageAt(fileToConcat(masterT, this.masterCurve), curve);
    return Number.isFinite(fileTime) ? fileTime : masterT;
  }

  /** For the playback log: how far each camera is ahead of where the master
   *  says it should be, in seconds of its own file. */
  drifts(): Map<string, number> {
    const masterT = this.master.currentTime;
    return new Map(
      this.slaves.map((s, i) => [
        this.slaveLabels[i],
        s.currentTime - this.slaveTime(i, masterT),
      ]),
    );
  }

  /** Ends a camera that WebKitGTK started over at the end of its clip. */
  private attachRestartCheck(): void {
    if (!ENABLE_DRIFT_REANCHOR) return;
    const watch = (v: HTMLVideoElement, label: string, end: () => void) => {
      const stop = watchForRestart(v, () => {
        logPlayback(`${label} started over by itself at its end, stopping it`);
        end();
      });
      this.cleanups.push(stop);
    };
    watch(this.master, this.masterLabel, () => this.endMaster());
    this.slaves.forEach((s, i) =>
      watch(s, this.slaveLabels[i], () => {
        this.held.delete(s);
        s.pause();
        seekVideo(s, s.duration);
      }),
    );
  }

  private attachPauseGuard(): void {
    const m = this.master;
    const onPause = () => {
      if (this.disposed || this.pauseIntentional || this.waitingSince !== null) return;
      const { isPlaying } = useStore.getState();
      if (isPlaying && m.paused && !m.ended) {
        logPlayback(`${this.masterLabel} paused by itself, playing again`);
        void this.play();
      }
    };
    m.addEventListener("pause", onPause);
    this.cleanups.push(() => m.removeEventListener("pause", onPause));
  }

  // Authoritative writer of store.currentTime. The rVFC tick in start()
  // ALSO writes the store, but on WebKitGTK (Linux) the rVFC callback
  // does not fire under the GStreamer playback pipeline — observed as a
  // permanently-zero timeline playhead and time counter during playback.
  // `timeupdate` is part of the HTML5 video spec and fires at ~4Hz on
  // every UA, which is plenty for the timeline indicator. On Chromium
  // (Windows) both fire; same-value writes don't churn React because
  // Zustand short-circuits identical state.
  private attachTimeUpdate(): void {
    const m = this.master;
    const onTimeUpdate = (event: Event) => {
      if (this.disposed) return;
      noteClock(m.currentTime, event.type);
      useStore.getState().setCurrentTime(m.currentTime);
    };
    m.addEventListener("timeupdate", onTimeUpdate);
    m.addEventListener("seeked", onTimeUpdate);
    this.cleanups.push(() => {
      m.removeEventListener("timeupdate", onTimeUpdate);
      m.removeEventListener("seeked", onTimeUpdate);
    });
  }

  // Polls each video for a frozen `currentTime` while playback is
  // active and kicks any video that has stalled. See the file-level
  // ENABLE_STALL_WATCHDOG comment for why this exists. No-op outside
  // the WebKit-based platforms where the bug appears.
  private attachStallWatchdog(): void {
    if (!ENABLE_STALL_WATCHDOG) return;
    const handle = setInterval(() => {
      if (this.disposed || this.pauseIntentional || this.isStarting()) return;
      if (!useStore.getState().isPlaying) return;
      this.checkOne(this.master, this.masterLabel);
      for (let i = 0; i < this.slaves.length; i++) {
        // Kicking one that is out of footage would restart it at 0:00.
        if (isPastEnd(this.slaves[i], this.slaves[i].currentTime)) continue;
        this.checkOne(this.slaves[i], this.slaveLabels[i]);
      }
    }, WATCHDOG_INTERVAL_MS);
    this.cleanups.push(() => clearInterval(handle));
  }

  /** Whether the master hasn't started to play yet. */
  private isStarting(): boolean {
    if (!this.startPending || !this.startedFrom) return this.startPending;
    const waited = performance.now() - this.startedFrom.at;
    const moved = this.master.currentTime - this.startedFrom.time;
    if (moved < STARTED_AFTER_S && waited < MAX_START_MS) return true;
    logPlayback(
      `${this.masterLabel} ${moved < STARTED_AFTER_S ? "doesn't move" : "plays"}, but its ` +
        `start isn't finished after ${Math.round(waited)} ms`,
    );
    this.startPending = false;
    return false;
  }

  private checkOne(v: HTMLVideoElement, label: string): void {
    // A paused / ended / not-yet-buffered video is not "stalled" —
    // forget any prior reading so the next live state starts fresh.
    if (v.paused || v.ended || v.seeking || v.readyState < 2) {
      this.watchdogState.delete(v);
      return;
    }
    const now = performance.now();
    const t = v.currentTime;
    const entry = this.watchdogState.get(v);
    if (!entry) {
      this.watchdogState.set(v, {
        lastTime: t,
        lastChangedAt: now,
        lastKickAt: 0,
      });
      return;
    }
    if (t !== entry.lastTime) {
      entry.lastTime = t;
      entry.lastChangedAt = now;
      return;
    }
    const stalledMs = now - entry.lastChangedAt;
    const sinceKickMs = now - entry.lastKickAt;
    if (stalledMs >= WATCHDOG_STALL_MS && sinceKickMs >= WATCHDOG_COOLDOWN_MS) {
      console.warn(
        `[sync] watchdog: ${label} stuck at ${t.toFixed(3)}s for ${Math.round(
          stalledMs,
        )}ms — kicking pipeline`,
      );
      logPlayback(
        `${label} stuck at ${t.toFixed(2)} for ${Math.round(stalledMs)} ms, restarting it`,
      );
      entry.lastKickAt = now;
      this.kickStalled(v, label);
    }
  }

  private kickStalled(v: HTMLVideoElement, label: string): void {
    // pause()→play() forces WebKit's pipeline (GStreamer on Linux,
    // AVFoundation on macOS) to flush its decoder state. This is the
    // same operation the user performs manually to unstick a frozen
    // channel — automating it removes the workaround burden.
    //
    // For the master we must briefly suppress the pause-guard, which
    // otherwise tries to auto-resume on the pause event and races our
    // play() call.
    const isMaster = v === this.master;
    const generation = this.transportGeneration;
    const kickedAt = performance.now();
    let over = false;
    // Only once: a late end must not interfere with a newer restart.
    const finish = () => {
      clearTimeout(timer);
      if (over) return;
      over = true;
      if (isMaster && generation === this.transportGeneration && !this.disposed) {
        this.pauseIntentional = false;
      }
    };
    const timer = setTimeout(() => {
      if (generation === this.transportGeneration) {
        logPlayback(`${label} restart still isn't finished after ${MAX_RESTART_MS} ms`);
      }
      finish();
    }, MAX_RESTART_MS);
    if (isMaster) this.pauseIntentional = true;
    try {
      v.pause();
    } catch {
      // ignore — pause is best-effort
    }
    v.play()
      .catch((e) => {
        console.warn("[sync] watchdog: kick play() rejected:", e);
      })
      .finally(() => {
        logPlayback(
          `${label} restart finished after ${Math.round(performance.now() - kickedAt)} ms`,
        );
        finish();
      });
  }

  // See the ENABLE_DRIFT_REANCHOR comment. Slow-timer reconciler that
  // keeps slaves aligned with — and playing alongside — the master on
  // WebKit-based pipelines, where per-frame correction is off. No-op
  // elsewhere (Chromium corrects per frame in start()'s tick).
  private attachSlaveReconciler(): void {
    if (!ENABLE_DRIFT_REANCHOR) return;
    const lastActionAt = new WeakMap<HTMLVideoElement, number>();
    const handle = setInterval(() => {
      if (this.disposed || this.pauseIntentional || this.isStarting()) return;
      if (!useStore.getState().isPlaying) return;
      if (
        this.master.readyState < 2 ||
        this.master.paused ||
        this.master.seeking
      ) {
        return;
      }
      const masterT = this.master.currentTime;
      const now = performance.now();
      // Master file-time → concat-time, so curved slaves can be mapped to
      // their own axis below (mirrors seek()). Null when there's no curve
      // (Original mode): every slave then shares the master's file-time.
      const concatT =
        this.masterCurve && this.masterCurve.length > 0
          ? fileToConcat(masterT, this.masterCurve)
          : null;
      for (let i = 0; i < this.slaves.length; i++) {
        const slave = this.slaves[i];
        // A slave held in a coverage gap must stay paused/black — the gap
        // loop owns it. Skip.
        if (this.slaveInGap[i] || this.held.has(slave)) continue;
        if (slave.readyState < 2 || slave.ended || slave.seeking) continue;

        // Resolve this slave's correct file-time for the master's current
        // position. A curved slave lives on its own axis (gap-closed
        // and/or a per-channel speed curve), so map through its curve
        // exactly as seek() does; a curveless slave (Original mode, or a
        // full-coverage channel with no curve) shares the master file-time.
        const curve = this.slaveCurves[i];
        let target = masterT;
        if (curve && curve.length > 0 && concatT !== null) {
          const cov = coverageAt(concatT, curve);
          // Not covered here → it's entering a gap the gap loop hasn't
          // processed yet; leave it alone rather than fight that.
          if (!cov.covered || !Number.isFinite(cov.fileTime)) continue;
          target = cov.fileTime;
        }

        if (this.isFinished(slave, target)) continue;
        const ahead = slave.currentTime - target;
        const drift = Math.abs(ahead);
        const needsResume = slave.paused;
        if (!needsResume && ahead > HOLD_AHEAD_S && ahead <= MAX_HOLD_AHEAD_S) {
          logPlayback(
            `${this.slaveLabels[i]} is ${ahead.toFixed(2)} s ahead, ` +
              `waiting for ${this.masterLabel}`,
          );
          this.hold(slave);
          continue;
        }
        if (!needsResume && drift <= REANCHOR_DRIFT_S) continue;
        // One action per slave per cooldown window — never a per-tick
        // storm that would re-create the thrash loop SKIP_DRIFT_CORRECTION
        // exists to avoid.
        if (now - (lastActionAt.get(slave) ?? -Infinity) < REANCHOR_COOLDOWN_MS)
          continue;
        if (!needsResume && ahead < 0 && -ahead <= MAX_WAIT_BEHIND_S) {
          logPlayback(
            `${this.slaveLabels[i]} is ${(-ahead).toFixed(2)} s behind, waiting for it`,
          );
          lastActionAt.set(slave, now);
          this.waitForSlaves();
          return;
        }
        lastActionAt.set(slave, now);
        if (drift > REANCHOR_DRIFT_S) {
          this.moveSlave(i, target);
        }
        if (needsResume) logPlayback(`${this.slaveLabels[i]} had stopped, playing it again`);
        if (needsResume) this.resumeSlave(slave, target);
      }
    }, REANCHOR_INTERVAL_MS);
    this.cleanups.push(() => clearInterval(handle));
  }

  private waitForPendingSeek(video: HTMLVideoElement): Promise<void> {
    if (!video.seeking) return Promise.resolve();
    return new Promise((resolve) => {
      const finish = () => {
        clearTimeout(timeout);
        video.removeEventListener("seeked", finish);
        video.removeEventListener("error", finish);
        video.removeEventListener("emptied", finish);
        this.pendingSeeks.delete(finish);
        resolve();
      };
      // A broken channel must not hold transport indefinitely. If it is still
      // seeking afterwards, leave it to the existing slave reconciler.
      const limit = video === this.master ? MAX_MASTER_SEEK_MS : MAX_SEEK_MS;
      const timeout = setTimeout(finish, limit);
      video.addEventListener("seeked", finish);
      video.addEventListener("error", finish);
      video.addEventListener("emptied", finish);
      this.pendingSeeks.add(finish);
    });
  }

  async play(): Promise<void> {
    if (this.disposed) return;
    const generation = ++this.transportGeneration;
    this.startPending = true;
    this.startedFrom = null;
    const askedAt = performance.now();
    logPlayback("Play");
    this.watchdogState = new WeakMap();
    this.held.clear();
    this.waitingSince = null;
    for (const finish of this.pendingSeeks) finish();
    this.pauseIntentional = true;
    // Pause must remain available while a decoder's play Promise is pending.
    useStore.getState().setIsPlaying(true);
    try {
      // Playing again after the end starts over. Send every camera back, or a
      // longer clip stays at its end. It may still be running, so hold it
      // until all of them can start together.
      if (this.master.ended) {
        this.slaves.forEach((s) => s.pause());
        this.moveTo(0);
      }
      const speed = useStore.getState().speed;
      this.master.playbackRate = speed;
      this.slaves.forEach((s) => (s.playbackRate = speed));
      await Promise.all(
        [this.master, ...this.slaves].map((v) => this.waitForPendingSeek(v)),
      );
      if (this.disposed || generation !== this.transportGeneration) return;
      if (this.master.seeking) throw new Error("Video seek did not complete");

      if (ENABLE_DRIFT_REANCHOR && this.skipToEnd()) return;

      this.pauseIntentional = false;
      // Start every live pipeline in the same turn; waiting for the master
      // first lets a slow decoder leave the other cameras behind.
      this.startedFrom = { time: this.master.currentTime, at: performance.now() };
      const masterStart = this.master.play();
      this.slaves.forEach((s, i) => {
        if (this.slaveInGap[i] || s.seeking) return;
        this.resumeSlave(s, this.slaveTime(i, this.master.currentTime));
      });
      await masterStart;
      if (this.disposed || generation !== this.transportGeneration) return;
      this.startPending = false;
      logPlayback(`Started after ${Math.round(performance.now() - askedAt)} ms`);
      useStore.getState().setIsPlaying(true);
    } catch (e) {
      if (this.disposed || generation !== this.transportGeneration) return;
      const aborted = e instanceof DOMException && e.name === "AbortError";
      // It already counted as started, and pausing it to restart it or to wait
      // for another camera ended this play(). That plays it again itself.
      if (aborted && !this.startPending) return;
      // A media error's message can hold the file's address, so only its name.
      logPlayback(
        `Couldn't play: ${e instanceof DOMException ? e.name : e instanceof Error ? e.message : "unknown"}`,
      );
      this.pause();
      if (aborted) return;
      console.error("SyncEngine.play failed:", e);
      useStore.getState().setError(
        e instanceof Error ? e.message : "playback failed",
      );
    }
  }

  /** Ends playback instead of starting it, if almost nothing is left. */
  private skipToEnd(): boolean {
    const m = this.master;
    // Some clips are this short.
    if (m.currentTime < END_MARGIN_S) return false;
    if (!(m.duration - m.currentTime < MIN_LEFT_S * m.playbackRate)) return false;
    logPlayback("Too close to the end to play");
    this.endMaster();
    return true;
  }

  /** What happens when the master has played to its end. */
  private endMaster(): void {
    const m = this.master;
    ++this.transportGeneration;
    this.startPending = false;
    this.pauseIntentional = true;
    m.pause();
    if (useStore.getState().isPlaying) m.dispatchEvent(new Event("ended"));
    // Otherwise the next clip follows.
    if (!useStore.getState().isPlaying) {
      this.pause();
      // Play then starts from the beginning, as after any other end.
      seekVideo(m, m.duration);
    }
  }

  pause(): void {
    if (this.disposed) return;
    ++this.transportGeneration;
    this.startPending = false;
    this.pauseIntentional = true;
    this.held.clear();
    this.waitingSince = null;
    for (const finish of this.pendingSeeks) finish();
    if (useStore.getState().isPlaying) logPlayback("Stopped");
    useStore.getState().setIsPlaying(false);
    this.master.pause();
    this.slaves.forEach((s) => s.pause());
  }

  // `t` is a position on the MASTER's time axis (file-time in tiered
  // mode, segment-local in Original). Channels do NOT share one axis once
  // per-channel curves exist: a gappy rear lives on its own (shorter)
  // file-time. So we map the master position to the shared concat-time
  // (trip clock) and position every slave independently through its own
  // curve. Without this, seeking/tier-switching sent slaves to the
  // master's file-time and the rear landed somewhere unrelated.
  seek(t: number): void {
    if (this.disposed) return;
    if (!ENABLE_DRIFT_REANCHOR || !useStore.getState().isPlaying) {
      this.moveTo(t);
      return;
    }
    // Stop, move, and let play() start every camera together once all of them
    // have arrived.
    this.pauseIntentional = true;
    this.master.pause();
    this.slaves.forEach((s) => s.pause());
    this.moveTo(t);
    void this.play();
  }

  private moveTo(t: number): void {
    const duration = Number.isFinite(this.master.duration)
      ? this.master.duration
      : Infinity;
    const clamped = Math.min(Math.max(0, t), duration);
    logPlayback(`Seek to ${clamped.toFixed(2)}`, "seek");
    resetClock();
    seekVideo(this.master, clamped);
    this.positionSlaves(clamped);
  }

  private positionSlaves(clamped: number): void {
    if (!this.masterCurve || this.masterCurve.length === 0) {
      // Original mode: all channels share the segment-local axis.
      const { isPlaying, setCurrentTime } = useStore.getState();
      this.slaves.forEach((s) => {
        seekVideo(s, clamped);
        // A clip that had ended is paused, and doesn't start by itself.
        if (isPlaying && s.paused && !this.pauseIntentional) {
          this.resumeSlave(s, clamped);
        }
      });
      setCurrentTime(clamped);
      return;
    }

    const concatT = fileToConcat(clamped, this.masterCurve);
    const store = useStore.getState();
    const playing = store.isPlaying;
    for (let i = 0; i < this.slaves.length; i++) {
      const slave = this.slaves[i];
      const curve = this.slaveCurves[i];
      if (!curve || curve.length === 0) {
        seekVideo(slave, clamped); // full-coverage, no curve info
        continue;
      }
      const cov = coverageAt(concatT, curve);
      if (Number.isFinite(cov.fileTime)) seekVideo(slave, cov.fileTime);
      this.slaveInGap[i] = !cov.covered;
      this.slaveLabels[i] &&
        store.setChannelGapped(this.slaveLabels[i], !cov.covered);
      if (cov.covered) {
        this.gapPaused.delete(slave);
        if (playing && slave.paused && !this.pauseIntentional) {
          this.resumeSlave(slave, cov.fileTime);
        }
      } else {
        this.gapPaused.add(slave);
        if (!slave.paused) {
          try {
            slave.pause();
          } catch {
            /* best-effort */
          }
        }
      }
    }
    useStore.getState().setCurrentTime(clamped);
  }

  setSpeed(rate: number): void {
    if (this.disposed) return;
    logPlayback(`Speed ${rate}x`);
    this.master.playbackRate = rate;
    this.slaves.forEach((s) => (s.playbackRate = rate));
  }
}
