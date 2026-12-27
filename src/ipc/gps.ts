import { Channel, invoke } from "@tauri-apps/api/core";
import type { CameraKind, GpsBatchItem, GpsPoint } from "../types/model";

/**
 * A GPS extraction request. The backend dispatches to a brand-specific
 * decoder based on `cameraKind` because each dashcam stores GPS in its own
 * proprietary layout (ShenShu meta-track for Wolf Box, gps0 atom for
 * Miltona, nothing at all for Thinkware, etc.). Pairs each segment's
 * master channel path with the `cameraKind` the scanner identified.
 */
export interface GpsRequest {
  path: string;
  cameraKind: CameraKind;
}

export function extractGps(
  path: string,
  cameraKind: CameraKind,
): Promise<GpsPoint[]> {
  return invoke<GpsPoint[]>("extract_gps", { path, cameraKind });
}

export interface GpsProgress {
  /** Clips read so far, which can be ahead of the clips handed over. */
  done: number;
  total: number;
  items: GpsBatchItem[];
}

/**
 * Read the clips' GPS, starting with `requests[first]`, and hand over each
 * clip as it is ready. Resolves when every clip was handed over, or when
 * another call stopped this one.
 */
export function readTripGps(
  requests: GpsRequest[],
  first: number,
  onProgress: (progress: GpsProgress) => void,
): Promise<void> {
  const channel = new Channel<GpsProgress>();
  channel.onmessage = onProgress;
  return invoke<void>("read_trip_gps", { requests, first, onProgress: channel });
}

/**
 * Fetch trip-stitched GPS archived in the DB (migration 0012). Returns
 * an empty array when no row exists — caller falls back to
 * `readTripGps` over the segment files. Populated as a side effect
 * of timelapse encoding so the map and speed graph keep working after
 * "Delete originals".
 */
export function loadTripGps(tripId: string): Promise<GpsPoint[]> {
  return invoke<GpsPoint[]>("load_trip_gps", { tripId });
}

/**
 * Write a diagnostic dump of a Miltona `.MOV` file's `gps0` atom. Used by
 * the "Export GPS debug" UI button to collect ground-truth samples while
 * the lat/lon encoding is still being finalized. Returns the path of the
 * written text file so the UI can show it / offer to open it.
 */
export function dumpMiltonaGpsDebug(path: string): Promise<string> {
  return invoke<string>("dump_miltona_gps_debug", { path });
}
