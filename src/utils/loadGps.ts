import { type GpsRequest, loadTripGps, readTripGps } from "../ipc/gps";
import { useStore } from "../state/store";
import type { GpsBatchItem, GpsPoint, Segment, Trip } from "../types/model";

/** The trip's clips that can have GPS and still have their original. */
function gpsClips(trip: Trip): Segment[] {
  return trip.segments.filter((s) => s.gpsSupported && s.channels[0]?.filePath);
}

/** Has every clip that can have GPS been read? Until then, a missing route
 *  doesn't mean there is none. */
export function allGpsRead(trip: Trip, gpsByFile: Record<string, GpsPoint[]>) {
  return gpsClips(trip).every((s) => gpsByFile[s.channels[0].filePath]);
}

/** Counts loads, so that an older one stops showing its GPS. */
let loads = 0;

/** Load the GPS of the trip in the player. */
export async function loadGps(trip: Trip) {
  const id = ++loads;
  const isCurrent = () => id === loads;
  const tripId = trip.id;
  useStore.setState({ gpsProgress: null });

  // Trip-stitched GPS from the timelapse encoder (migration 0012's
  // trip_gps table). Used by tiered playback (8x/16x/60x) and by
  // the map's trip-wide track. Populating this is required for
  // archive-only trips where the source segments are gone.
  try {
    const archived = await loadTripGps(tripId);
    if (archived.length > 0) {
      useStore.setState((s) => ({
        tripGpsByTrip: { ...s.tripGpsByTrip, [tripId]: archived },
      }));
    }
  } catch (e) {
    console.error("loadTripGps failed:", e);
  }

  if (!isCurrent()) return;

  // Archive-only trips have no segment files to extract from. An empty read
  // only stops the one for the trip that was open before.
  if (trip.archiveOnly) return readClips([], 0, isCurrent);

  // Per-segment GPS for Original playback mode. MapPanel uses this
  // pool (gpsByFile, indexed by file path) to drive the vehicle
  // marker when playing source segments — the archived trip-wide
  // pool is indexed by trip-time and only fits tiered modes. We
  // populate BOTH so the player works in every mode regardless of
  // whether a trip_gps row exists for this trip. Earlier code
  // returned here when archived was available, which made every
  // trip with an archived GPS row show "No GPS data for this
  // segment" during Original playback.
  const clips = gpsClips(trip);
  const requests = clips.map((s) => ({
    path: s.channels[0].filePath,
    cameraKind: s.cameraKind,
  }));
  const { activeSegmentId } = useStore.getState();
  const first = Math.max(
    0,
    clips.findIndex((s) => s.id === activeSegmentId),
  );
  await readClips(requests, first, isCurrent);
}

/** How often the map and speed graph take in newly read clips. */
const SHOW_EVERY_MS = 250;

/** Read the clips' GPS, showing it as it arrives. On a slow drive this can
 *  take minutes the first time; after that it comes from a cache. */
async function readClips(
  requests: GpsRequest[],
  first: number,
  isCurrent: () => boolean,
) {
  let waiting: GpsBatchItem[] = [];
  let progress = { done: 0, total: requests.length };
  let timer: ReturnType<typeof setTimeout> | undefined;
  let finished = false;

  const show = () => {
    timer = undefined;
    if (!isCurrent()) return;
    const items = waiting;
    waiting = [];
    useStore.setState((s) => ({
      gpsProgress: finished ? null : progress,
      gpsByFile: {
        ...s.gpsByFile,
        ...Object.fromEntries(items.map((i) => [i.filePath, i.points])),
      },
    }));
  };

  if (requests.length > 0) useStore.setState({ gpsProgress: progress });
  try {
    await readTripGps(requests, first, ({ done, total, items }) => {
      progress = { done, total };
      waiting.push(...items);
      // The last messages can arrive after the promise has settled.
      timer ??= setTimeout(show, SHOW_EVERY_MS);
    });
  } catch (e) {
    console.error("GPS extraction failed:", e);
    // Don't leave the map waiting for clips that won't come.
    const { gpsByFile } = useStore.getState();
    waiting.push(
      ...requests
        .filter((r) => !gpsByFile[r.path])
        .map((r) => ({ filePath: r.path, points: [] })),
      ...waiting.splice(0),
    );
  }
  finished = true;
  clearTimeout(timer);
  show();
}
