import { describe, expect, it } from "vitest";
import type { Segment, Trip } from "../types/model";
import { type DeleteFacts, type DeleteItem, planDelete } from "./deletePlan";

const item = (id: string, extra: Partial<Trip> = {}): DeleteItem => {
  const segments = [
    { id: `${id}-1`, sizeBytes: 5, isEvent: false, channels: [{}, {}] },
  ] as unknown as Segment[];
  return { trip: { id, segments, ...extra } as Trip, segments };
};
const complete = (tripId: string) => ({ tripId, expected: 3, missing: [], unsupported: [] });
const incomplete = (tripId: string) => ({
  tripId,
  expected: 3,
  missing: [{ tier: "8x" as const, channel: "F" as const, outdated: false }],
  unsupported: [],
});
const facts = (extra: Partial<DeleteFacts> = {}): DeleteFacts => ({
  timelapses: [complete("ok"), incomplete("bad")],
  scans: [],
  keptIds: new Set(),
  eventIds: new Set(),
  avis: [],
  previews: [],
  library: [],
  ...extra,
});

describe("planDelete", () => {
  it("needs no tick when nothing is at risk", () => {
    const plan = planDelete("trips", [item("ok")], facts(), false);
    expect(plan).toMatchObject({ risks: [], blocked: false, segmentCount: 1, fileCount: 2, bytes: 5 });
  });

  it("needs a tick to delete the whole library, but not all originals", () => {
    const items = [item("ok"), item("ok2")];
    const all = facts({ library: items.map((i) => i.trip) });
    for (const kind of ["trips", "clips"] as const) {
      expect(planDelete(kind, items, all, false).blocked).toBe(true);
      expect(planDelete(kind, items, all, true).blocked).toBe(false);
      expect(planDelete(kind, items.slice(1), all, false).blocked).toBe(false);
    }
    expect(planDelete("originals", items, all, false).risks).toEqual([]);
  });

  it.each(["trips", "clips"] as const)("blocks %s with Keep clips until accepted", (kind) => {
    const kept = facts({ keptIds: new Set(["ok-1"]) });
    expect(planDelete(kind, [item("ok")], kept, false).blocked).toBe(true);
    expect(planDelete(kind, [item("ok")], kept, true).blocked).toBe(false);
  });

  it("blocks a trip without complete timelapses until accepted", () => {
    expect(planDelete("trips", [item("bad")], facts(), false).blocked).toBe(true);
    expect(planDelete("trips", [item("bad")], facts(), true).blocked).toBe(false);
  });

  it("counts the AVI files that go with their videos", () => {
    const avi = (name: string, video: string | null) => ({ name, sizeBytes: 7, video, tooShort: false });
    const avis = [avi("a.avi", "a.mp4"), avi("b.avi", "b.mp4"), avi("c.avi", null)];
    const ok = item("ok");
    for (const filePath of ["/lib/Videos/a.mp4", "C:\\lib\\Videos\\a.mp4"]) {
      ok.segments[0].channels = [{ filePath, label: "Front" }] as never;
      const plan = planDelete("trips", [ok], facts({ avis }), false);
      expect(plan.avis).toEqual({ count: 1, bytes: 7 });
    }
    expect(planDelete("trips", [item("x")], facts(), false).avis.count).toBe(0);
  });

  it("counts the previews that go with their videos", () => {
    const preview = (path: string, video: string | null) => ({ path, sizeBytes: 3, video });
    const previews = [
      preview("/lib/a_1.MP4", "/lib/a.MP4"),
      preview("/lib/b_1.MP4", "/lib/b.MP4"),
      preview("/lib/c_1.MP4", null),
    ];
    const ok = item("ok");
    ok.segments[0].channels = [{ filePath: "/lib/a.MP4", label: "Front" }] as never;
    const plan = planDelete("trips", [ok], facts({ previews }), false);
    expect(plan.previews).toEqual({ count: 1, bytes: 3 });
  });

  it("counts cameras without timelapses as a risk", () => {
    const timelapses = [{ ...complete("ok"), unsupported: ["Channel A"] }];
    const plan = planDelete("originals", [item("ok")], facts({ timelapses }), false);
    expect(plan).toMatchObject({ blocked: true, skipped: 1 });
    expect(plan.risks[1]).toContain("Channel A camera");
  });

  it("skips risky trips when deleting originals, unless accepted", () => {
    const items = [item("ok"), item("bad")];
    const plan = planDelete("originals", items, facts(), false);
    expect(plan.items.map((i) => i.trip.id)).toEqual(["ok"]);
    expect(plan).toMatchObject({ skipped: 1, blocked: false });
    expect(planDelete("originals", items, facts(), true).items).toHaveLength(2);
    expect(planDelete("originals", [item("bad")], facts(), false).blocked).toBe(true);
  });

  it("only warns about unscanned footage, events and last copies", () => {
    const scans = [
      {
        tripId: "ok",
        perScan: [
          { scanId: "x", totalSegments: 1, doneCount: 0, staleCount: 0, failedCount: 0, notRunCount: 1, sampleFailures: [] },
        ],
      },
    ];
    const plan = planDelete(
      "trips",
      [item("ok", { archiveOnly: true })],
      facts({ scans, eventIds: new Set(["ok-1"]) }),
      false,
    );
    expect(plan.warnings).toHaveLength(3);
    expect(plan.blocked).toBe(false);
  });
});
