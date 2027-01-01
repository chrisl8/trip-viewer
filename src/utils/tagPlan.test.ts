import { describe, expect, it } from "vitest";
import type { Segment, Tag, Trip } from "../types/model";
import { planTagChange } from "./tagPlan";

const segments = [
  { id: "a" },
  { id: "b" },
  { id: "gone", isTombstone: true },
] as unknown as Segment[];
const items = [
  { trip: { id: "t", segments } as Trip, segments },
  { trip: { id: "old", segments: [] as Segment[] } as Trip, segments: [] },
];
const tags = new Map([["a", [{ name: "keep", source: "user" } as Tag]]]);

describe("planTagChange", () => {
  it("counts only the segments that will change", () => {
    expect(planTagChange(items, tags, "keep", true).changing).toEqual(["b"]);
    expect(planTagChange(items, tags, "keep", false).changing).toEqual(["a"]);
  });

  it("leaves out segments and trips without originals", () => {
    const plan = planTagChange(items, tags, "keep", true);
    expect(plan.segmentCount).toBe(2);
    expect(plan.trips.map((t) => [t.item.trip.id, t.count])).toEqual([["t", 2]]);
  });
});
