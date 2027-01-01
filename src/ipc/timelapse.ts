import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { oneFileWindow } from "../utils/oneFileWindow";

export type TimelapseTier = "8x" | "16x" | "60x";
export type TimelapseChannel = "F" | "I" | "R" | "ML" | "MR";
export type TimelapseJobStatus = "pending" | "running" | "done" | "failed";
export type TimelapseJobScope = "newOnly" | "failedOnly" | "rebuildAll";

export interface FfmpegCapabilities {
  version: string;
  nvencHevc: boolean;
  /** ffmpeg's name for the AMD or Intel encoder that passed its test. */
  hardwareEncoder: string | null;
}

export interface TimelapseSettings {
  ffmpegPath: string | null;
  capabilities: FfmpegCapabilities | null;
}

export interface TimelapseJobRow {
  tripId: string;
  tier: string;
  channel: string;
  status: TimelapseJobStatus;
  outputPath: string | null;
  errorMessage: string | null;
  ffmpegVersion: string | null;
  encoderUsed: string | null;
  createdAtMs: number;
  completedAtMs: number | null;
  /** Number of segments where this channel had no footage (the camera
   *  was off). Zero for full-coverage channels. The timelapse encodes
   *  the real footage only (fast GPU path) and the player shows a black
   *  overlay across these gaps. (Column name predates the
   *  no-black-placeholder redesign.) */
  paddedCount: number;
  /** JSON-serialized `CurveSegment[]` produced at encode time. Null
   *  for legacy rows (pre-speed-curve column) and pending/failed
   *  rows. The player uses this to map file-time ↔ concat-time in
   *  tiered playback. */
  speedCurveJson: string | null;
  /** On-disk size of `outputPath` in bytes. Null for non-done rows
   *  and for done rows encoded before migration 0009 whose backfill
   *  hasn't filled the column yet (or whose output file is missing). */
  outputSizeBytes: number | null;
}

export interface TimelapseStartEvent {
  total: number;
  tiers: string[];
}

export interface TimelapseProgressEvent {
  total: number;
  done: number;
  failed: number;
  /** See `TimelapseDoneEvent`. */
  cpuRetries: number;
  /** How much of the running jobs is finished, counted in jobs. */
  inProgress: number;
  currentTripId: string | null;
  currentTier: string | null;
  currentChannel: string | null;
}

export interface TimelapseDoneEvent {
  total: number;
  done: number;
  failed: number;
  /** Part of `done`: the graphics card failed and the CPU made it instead. */
  cpuRetries: number;
  cancelled: boolean;
}

export interface StartTimelapseArgs {
  tripIds: string[] | null;
  tiers: TimelapseTier[];
  channels: TimelapseChannel[];
  scope: TimelapseJobScope;
}

// ── Commands ───────────────────────────────────────────────────────────

export function getTimelapseSettings(): Promise<TimelapseSettings> {
  return invoke<TimelapseSettings>("get_timelapse_settings");
}

export function testFfmpeg(path: string): Promise<FfmpegCapabilities> {
  return invoke<FfmpegCapabilities>("test_ffmpeg", { path });
}

/** Wipe the cached ffmpeg path + capabilities from settings. After
 *  this resolves, `getTimelapseSettings()` returns nulls. */
export function clearTimelapseSettings(): Promise<void> {
  return invoke<void>("clear_timelapse_settings");
}

/** macOS only: returns true if the file has the `com.apple.quarantine`
 *  extended attribute. Always false on Windows/Linux, so it's safe to
 *  call unconditionally after a `testFfmpeg` failure. */
export function isFfmpegQuarantined(path: string): Promise<boolean> {
  return invoke<boolean>("is_ffmpeg_quarantined", { path });
}

/** macOS only: strip `com.apple.quarantine` from the binary so
 *  Gatekeeper will run it. Errors on non-macOS platforms. */
export function clearFfmpegQuarantine(path: string): Promise<void> {
  return invoke<void>("clear_ffmpeg_quarantine", { path });
}

/** `gpuFellBack`: the graphics card worked when ffmpeg was set up but not now, so
 *  this run uses the much slower CPU encoder. */
export function startTimelapse(
  args: StartTimelapseArgs,
): Promise<{ gpuFellBack: boolean }> {
  return invoke("start_timelapse", { args });
}

export function cancelTimelapse(): Promise<void> {
  return invoke<void>("cancel_timelapse");
}

export function listTimelapseJobs(): Promise<TimelapseJobRow[]> {
  return invoke<TimelapseJobRow[]>("list_timelapse_jobs");
}

/** Timelapse completeness of one trip. `expected` covers every speed for
 *  every camera that recorded; `missing` is what isn't finished, whose
 *  file is gone from disk, or (`outdated`) lacks some of the footage.
 *  `unsupported` names cameras that timelapses can't show, like "Channel A". */
export interface TripCoverage {
  tripId: string;
  expected: number;
  missing: {
    tier: TimelapseTier;
    channel: TimelapseChannel;
    outdated: boolean;
  }[];
  unsupported: string[];
}

export function tripTimelapseCoverage(
  tripIds: string[],
): Promise<TripCoverage[]> {
  return invoke<TripCoverage[]>("trip_timelapse_coverage", { tripIds });
}

export interface PruneSummary {
  trashed: number;
  bytesReclaimed: number;
  sample: string[];
}

/** Move every orphan timelapse file (DB-unreferenced) under
 *  `<archive>/Timelapses/` to trash. */
export function pruneOrphanTimelapseFiles(): Promise<PruneSummary> {
  return invoke<PruneSummary>("prune_orphan_timelapse_files");
}

/** Read-only count of orphan timelapse files. Drives the
 *  "needs attention" badge on the Prune button. */
export function countOrphanTimelapseFiles(): Promise<number> {
  return invoke<number>("count_orphan_timelapse_files");
}


/**
 * File-picker for the ffmpeg binary. Filters to .exe on Windows; Unix
 * systems allow any file since the binary has no extension. Returns
 * the selected absolute path or null if the user cancelled.
 */
export async function pickFfmpegBinary(): Promise<string | null> {
  const isWindows = navigator.userAgent.toLowerCase().includes("windows");
  const selected = await oneFileWindow(() =>
    open({
      multiple: false,
      directory: false,
      title: "Locate your ffmpeg executable",
      filters: isWindows
        ? [{ name: "Executable", extensions: ["exe"] }]
        : undefined,
    }),
  );
  if (typeof selected === "string") return selected;
  return null;
}

// ── Event listeners ────────────────────────────────────────────────────

export function onTimelapseStart(
  cb: (e: TimelapseStartEvent) => void,
): Promise<UnlistenFn> {
  return listen<TimelapseStartEvent>("timelapse:start", (e) => cb(e.payload));
}

export function onTimelapseProgress(
  cb: (e: TimelapseProgressEvent) => void,
): Promise<UnlistenFn> {
  return listen<TimelapseProgressEvent>("timelapse:progress", (e) =>
    cb(e.payload),
  );
}

export function onTimelapseDone(
  cb: (e: TimelapseDoneEvent) => void,
): Promise<UnlistenFn> {
  return listen<TimelapseDoneEvent>("timelapse:done", (e) => cb(e.payload));
}

/** Bracketed around the implicit pre-encode scan: fires `true` when the
 *  scan starts, `false` when it ends. Lets the UI show "scanning…"
 *  before `timelapse:start` arrives with the encode work total. */
export function onTimelapseScanning(
  cb: (active: boolean) => void,
): Promise<UnlistenFn> {
  return listen<boolean>("timelapse:scanning", (e) => cb(e.payload));
}

/** Fires `true` when encodes start waiting for free GPU memory, `false`
 *  when they resume (or the run ends). */
export function onTimelapseGpuWait(
  cb: (waiting: boolean) => void,
): Promise<UnlistenFn> {
  return listen<boolean>("timelapse:gpu-wait", (e) => cb(e.payload));
}
