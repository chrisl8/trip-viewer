import type { TripScanCoverage } from "../ipc/scanner";
import type { Segment, Tag, Trip } from "../types/model";
import { formatTripStart } from "./format";
import { type ScanState, scanState, totalBytes } from "./tripSummary";

export interface ManageFilter {
  text: string;
  /** Only trips shorter than this. Null = any length. */
  maxMinutes: number | null;
  unscanned: boolean;
  /** Only clips with at least one of these tags. */
  tags: string[];
  hideKept: boolean;
}

export const NO_FILTER: ManageFilter = {
  text: "",
  maxMinutes: null,
  unscanned: false,
  tags: [],
  hideKept: false,
};

export type ManageSortKey = "start" | "duration" | "size";

export interface ManageRow {
  trip: Trip;
  /** Clips that match the filter and still have their originals. */
  clips: Segment[];
  /** All of the trip's clips that still have their originals. */
  totalClips: number;
  /** False while the filter hides some clips: deleting the trip would then
   *  delete footage that isn't shown. */
  wholeTripShown: boolean;
  durationS: number;
  bytes: number | null;
  keptCount: number;
  eventCount: number;
  scan: ScanState | null;
}

/** Whether the filter can hide some of a trip's clips. */
export function filtersClips(filter: ManageFilter): boolean {
  return filter.tags.length > 0 || filter.hideKept;
}

/** Whether any filter is set. */
export function isFiltering(filter: ManageFilter): boolean {
  return (
    filtersClips(filter) ||
    filter.text.trim() !== "" ||
    filter.maxMinutes !== null ||
    filter.unscanned
  );
}

export function buildManageRows(
  trips: Trip[],
  tagsBySegment: Map<string, Tag[]>,
  /** Tags on a trip itself, for places passed in clips that are gone. */
  tagsByTrip: Map<string, Tag[]>,
  scans: TripScanCoverage[],
  filter: ManageFilter,
  /** Null = don't limit to these. */
  onlyTripIds: string[] | null,
  sort: { key: ManageSortKey; descending: boolean },
): ManageRow[] {
  const has = (s: Segment, name: string) =>
    tagsBySegment.get(s.id)?.some((t) => t.name === name) ?? false;
  const scanByTrip = new Map(scans.map((s) => [s.tripId, s]));
  const only = onlyTripIds && new Set(onlyTripIds);
  const words = filter.text.toLowerCase().split(/\s+/).filter(Boolean);

  const rows: ManageRow[] = [];
  for (const trip of trips) {
    if (only && !only.has(trip.id)) continue;
    const label =
      `${formatTripStart(trip.startTime)} ${trip.startTime}`.toLowerCase();
    if (!words.every((w) => label.includes(w))) continue;

    const all = trip.segments.filter((s) => !s.isTombstone);
    const durationS = trip.archiveOnly
      ? (Date.parse(trip.endTime) - Date.parse(trip.startTime)) / 1000
      : all.reduce((n, s) => n + s.durationS, 0);
    if (filter.maxMinutes !== null && durationS >= filter.maxMinutes * 60) {
      continue;
    }
    const scan = scanState(scanByTrip.get(trip.id));
    if (filter.unscanned && scan !== "none" && scan !== "partial") continue;

    const clips = all.filter(
      (s) =>
        !(filter.hideKept && has(s, "keep")) &&
        (filter.tags.length === 0 || filter.tags.some((t) => has(s, t))),
    );
    const tripMatches = tagsByTrip
      .get(trip.id)
      ?.some((t) => filter.tags.includes(t.name));
    if (filtersClips(filter) && clips.length === 0 && !tripMatches) continue;

    rows.push({
      trip,
      clips,
      totalClips: all.length,
      wholeTripShown: clips.length === all.length,
      durationS,
      bytes: totalBytes(all),
      keptCount: all.filter((s) => has(s, "keep")).length,
      eventCount: all.filter((s) => s.isEvent || has(s, "event")).length,
      scan,
    });
  }

  const value = (r: ManageRow) =>
    sort.key === "duration"
      ? r.durationS
      : sort.key === "size"
        ? (r.bytes ?? -1)
        : Date.parse(r.trip.startTime);
  const direction = sort.descending ? -1 : 1;
  return rows.sort((a, b) => direction * (value(a) - value(b)));
}
