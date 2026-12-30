import { describe, expect, it } from "vitest";
import type { TripScanCoverage } from "../ipc/scanner";
import type { Segment, Tag, Trip } from "../types/model";
import { buildManageRows, isFiltering, type ManageFilter, NO_FILTER } from "./manageRows";

const clip = (id: string, extra: Partial<Segment> = {}) =>
  ({ id, durationS: 60, sizeBytes: 10, isEvent: false, channels: [], ...extra }) as unknown as Segment;
const trip = (id: string, day: string, segments: Segment[], extra: Partial<Trip> = {}) =>
  ({
    id,
    startTime: `2026-12-${day}T08:00:00`,
    endTime: `2026-12-${day}T08:30:00`,
    segments,
    ...extra,
  }) as Trip;
const scan = (tripId: string, doneCount: number): TripScanCoverage => ({
  tripId,
  perScan: [
    { scanId: "x", totalSegments: 2, doneCount, staleCount: 0, failedCount: 0, notRunCount: 2 - doneCount, sampleFailures: [] },
  ],
});

const trips = [
  trip("long", "05", [clip("a"), clip("b"), clip("gone", { isTombstone: true, sizeBytes: null })]),
  trip("short", "06", [clip("c", { durationS: 20 })]),
  trip("archive", "07", [], { archiveOnly: true }),
];
const tags = new Map([
  ["a", [{ name: "stationary" } as Tag]],
  ["b", [{ name: "keep" } as Tag]],
]);
const tripTags = new Map([["archive", [{ name: "place_1" } as Tag]]]);
const build = (filter: Partial<ManageFilter>, scans: TripScanCoverage[] = [], only: string[] | null = null) =>
  buildManageRows(trips, tags, tripTags, scans, { ...NO_FILTER, ...filter }, only, {
    key: "start",
    descending: true,
  });
const ids = (rows: { trip: Trip }[]) => rows.map((r) => r.trip.id);

describe("isFiltering", () => {
  it("is false without a filter, including one that was cleared again", () => {
    expect(isFiltering(NO_FILTER)).toBe(false);
    expect(isFiltering({ ...NO_FILTER, text: " ", tags: [] })).toBe(false);
  });

  it.each([
    { text: "dec" },
    { maxMinutes: 2 },
    { unscanned: true },
    { tags: ["event"] },
    { hideKept: true },
  ])("is true for %o", (patch) => {
    expect(isFiltering({ ...NO_FILTER, ...patch })).toBe(true);
  });
});

describe("buildManageRows", () => {
  it("shows every trip whole without a filter, leaving out deleted clips", () => {
    const rows = build({});
    expect(ids(rows)).toEqual(["archive", "short", "long"]);
    expect(rows.every((r) => r.wholeTripShown)).toBe(true);
    expect(rows[2]).toMatchObject({ totalClips: 2, bytes: 20, keptCount: 1 });
  });

  it("marks a trip as not whole when a tag filter hides some clips", () => {
    const rows = build({ tags: ["stationary"] });
    expect(ids(rows)).toEqual(["long"]);
    expect(rows[0].clips.map((c) => c.id)).toEqual(["a"]);
    expect(rows[0].wholeTripShown).toBe(false);
  });

  it("finds a trip without clips by its own tags", () => {
    expect(ids(build({ tags: ["place_1"] }))).toEqual(["archive"]);
    expect(ids(build({ hideKept: true }))).not.toContain("archive");
  });

  it("does the same when Keep clips are hidden", () => {
    const long = build({ hideKept: true }).find((r) => r.trip.id === "long");
    expect(long?.wholeTripShown).toBe(false);
  });

  it("filters by date text, length and allowed trips", () => {
    expect(ids(build({ text: "2026-12-06" }))).toEqual(["short"]);
    expect(ids(build({ maxMinutes: 1 }))).toEqual(["short"]);
    expect(ids(build({}, [], ["long"]))).toEqual(["long"]);
  });

  it("finds trips that weren't fully scanned", () => {
    const scans = [scan("long", 1), scan("short", 2)];
    const rows = build({ unscanned: true }, scans);
    expect(ids(rows)).toEqual(["long"]);
    expect(rows[0].scan).toBe("partial");
  });
});
