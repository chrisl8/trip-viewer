import type { AviOriginal, CameraPreview } from "../ipc/library";
import type { TripScanCoverage } from "../ipc/scanner";
import type { TripCoverage } from "../ipc/timelapse";
import type { Segment, Trip } from "../types/model";
import { avisOf, sumAvis } from "./aviOriginals";
import { previewsOf, sumPreviews } from "./cameraPreviews";
import { describeMissing, isComplete } from "./timelapseCoverage";
import { plural, scanState, totalBytes } from "./tripSummary";

/** "trips": everything, timelapses included. "originals": all of a trip's
 *  recordings, keeping its timelapses. "clips": only the given recordings. */
export type DeleteKind = "trips" | "originals" | "clips";

export interface DeleteItem {
  trip: Trip;
  segments: Segment[];
}

/** Looked up fresh when the dialog opens. */
export interface DeleteFacts {
  timelapses: TripCoverage[];
  scans: TripScanCoverage[];
  keptIds: Set<string>;
  eventIds: Set<string>;
  avis: AviOriginal[];
  previews: CameraPreview[];
  /** Every trip in the library, to notice when all of it would go. */
  library: Trip[];
}

export interface DeletePlan {
  /** What will be deleted. In "originals" mode, trips that need the tick
   *  are left out until it is given. */
  items: DeleteItem[];
  skipped: number;
  /** Reasons the user has to tick a box first. */
  risks: string[];
  /** Worth knowing, but no tick needed. */
  warnings: string[];
  blocked: boolean;
  /** Leaves out segments whose originals are already gone. */
  segmentCount: number;
  /** One per camera and segment. */
  fileCount: number;
  /** Null if any size is unknown. */
  bytes: number | null;
  /** AVI files that the segments' videos were made from. They go too. */
  avis: { count: number; bytes: number };
  /** The camera's small copies of these videos. They go too. */
  previews: { count: number; bytes: number };
}

/** Is nothing in the library left out? A library of one trip doesn't count,
 *  since deleting that trip is an ordinary delete. */
function coversLibrary(items: DeleteItem[], library: Trip[]): boolean {
  const chosen = new Map(
    items.map((i) => [i.trip.id, new Set(i.segments.map((s) => s.id))]),
  );
  return (
    library.length > 1 &&
    library.every((trip) => {
      const ids = chosen.get(trip.id);
      return ids && trip.segments.every((s) => s.isTombstone || ids.has(s.id));
    })
  );
}

export function planDelete(
  kind: DeleteKind,
  items: DeleteItem[],
  facts: DeleteFacts,
  accepted: boolean,
): DeletePlan {
  const missing = new Map(
    facts.timelapses
      .filter((c) => !isComplete(c))
      .map((c) => [c.tripId, c]),
  );
  const isKept = (s: Segment) => facts.keptIds.has(s.id);
  const incomplete = items.filter((i) => missing.has(i.trip.id));
  const keptCount = items.reduce(
    (n, i) => n + i.segments.filter(isKept).length,
    0,
  );

  const risks: string[] = [];
  // "originals" is left out: freeing up space once every timelapse is done is
  // normal use, and the trips stay playable.
  if (kind !== "originals" && coversLibrary(items, facts.library)) {
    risks.push(
      `This is every ${kind === "trips" ? "trip" : "segment"} in your library.`,
    );
  }
  if (keptCount > 0) {
    risks.push(
      `${plural(keptCount, "segment")} ${keptCount === 1 ? "is" : "are"} marked Keep.`,
    );
  }
  if (incomplete.length > 0) {
    const which =
      items.length === 1
        ? "This trip's timelapses are"
        : `${incomplete.length} of ${items.length} trips ${incomplete.length === 1 ? "has" : "have"} timelapses that are`;
    risks.push(
      `${which} incomplete or out of date, so the originals are the only full copy.`,
    );
    if (items.length === 1) {
      risks.push(...describeMissing(missing.get(incomplete[0].trip.id)!));
    }
  }

  const risky = (i: DeleteItem) =>
    missing.has(i.trip.id) || i.segments.some(isKept);
  const acting =
    kind === "originals" && !accepted ? items.filter((i) => !risky(i)) : items;
  const segments = acting.flatMap((i) => i.segments);

  const warnings: string[] = [];
  const lastCopies = acting.filter((i) => i.trip.archiveOnly).length;
  if (kind === "trips" && lastCopies > 0) {
    warnings.push(
      `The originals of ${plural(lastCopies, "trip")} are already gone, so the timelapse is the last copy.`,
    );
  }
  const scans = new Map(facts.scans.map((s) => [s.tripId, s]));
  const unscanned = acting.filter((i) => {
    const state = scanState(scans.get(i.trip.id));
    return state === "none" || state === "partial";
  }).length;
  if (unscanned > 0) {
    warnings.push(
      `${plural(unscanned, "trip")} ${unscanned === 1 ? "has" : "have"} footage that was never scanned, so nothing has checked it for events or saved places.`,
    );
  }
  const events = segments.filter(
    (s) => s.isEvent || facts.eventIds.has(s.id),
  ).length;
  if (events > 0) {
    warnings.push(`This includes ${plural(events, "event segment")}.`);
  }

  return {
    items: acting,
    skipped: items.length - acting.length,
    risks,
    warnings,
    blocked: acting.length === 0 || (kind !== "originals" && risks.length > 0 && !accepted),
    segmentCount: segments.filter((s) => !s.isTombstone).length,
    fileCount: segments.reduce((n, s) => n + s.channels.length, 0),
    bytes: totalBytes(segments),
    avis: sumAvis(avisOf(segments, facts.avis)),
    previews: sumPreviews(previewsOf(segments, facts.previews)),
  };
}
