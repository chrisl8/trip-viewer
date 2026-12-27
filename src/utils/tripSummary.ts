import type { TripScanCoverage } from "../ipc/scanner";
import type { Segment } from "../types/model";

/** "1 trip", "3 trips". */
export function plural(n: number, noun: string): string {
  return `${n} ${noun}${n === 1 ? "" : "s"}`;
}

/** Total size, or null if any is unknown (a partial total would understate
 *  what is there). */
export function totalBytes(segments: Segment[]): number | null {
  let total = 0;
  for (const seg of segments) {
    if (seg.isTombstone) continue;
    if (seg.sizeBytes == null) return null;
    total += seg.sizeBytes;
  }
  return total;
}

export type ScanState = "none" | "partial" | "done";

/** How much of a trip any scan has looked at. Null when there is nothing to
 *  scan or the state isn't known. */
export function scanState(
  coverage: TripScanCoverage | undefined,
): ScanState | null {
  if (!coverage || coverage.perScan.length === 0) return null;
  const best = Math.max(
    ...coverage.perScan.map((s) =>
      s.totalSegments === 0 ? 1 : (s.doneCount + s.staleCount) / s.totalSegments,
    ),
  );
  return best >= 1 ? "done" : best > 0 ? "partial" : "none";
}
