import type { Trip } from "../types/model";

/**
 * Take deleted files out of the trips. A clip that still has another
 * camera's file keeps those; clips left with nothing are returned in
 * `emptied` (still in place) for the caller to remove.
 */
export function dropDeletedFiles(
  trips: Trip[],
  paths: string[],
): { trips: Trip[]; emptied: { tripId: string; segmentIds: string[] }[] } {
  const gone = new Set(paths);
  const emptied: { tripId: string; segmentIds: string[] }[] = [];
  const next = trips.map((trip) => {
    const segmentIds: string[] = [];
    let changed = false;
    const segments = trip.segments.map((seg) => {
      const channels = seg.channels.filter((c) => !gone.has(c.filePath));
      if (channels.length === seg.channels.length) return seg;
      if (channels.length === 0) {
        segmentIds.push(seg.id);
        return seg;
      }
      changed = true;
      return { ...seg, channels };
    });
    if (segmentIds.length > 0) emptied.push({ tripId: trip.id, segmentIds });
    return changed ? { ...trip, segments } : trip;
  });
  return { trips: next, emptied };
}
