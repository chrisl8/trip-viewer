import { describe, expect, it } from "vitest";
import { describeMissing, isComplete } from "./timelapseCoverage";

describe("describeMissing", () => {
  it("separates cameras lost entirely from ones missing a speed", () => {
    expect(
      describeMissing({
        tripId: "t",
        expected: 9,
        missing: [
          { channel: "F", tier: "8x", outdated: false },
          { channel: "F", tier: "16x", outdated: false },
          { channel: "F", tier: "60x", outdated: false },
          { channel: "R", tier: "16x", outdated: false },
          { channel: "R", tier: "60x", outdated: false },
        ],
        unsupported: [],
      }),
    ).toEqual([
      "No front camera timelapse at all",
      "Rear camera: no 16x or 60x",
    ]);
  });

  it("says when a finished timelapse lacks footage", () => {
    expect(
      describeMissing({
        tripId: "t",
        expected: 6,
        missing: [
          { channel: "F", tier: "8x", outdated: true },
          { channel: "F", tier: "16x", outdated: true },
          { channel: "R", tier: "8x", outdated: true },
          { channel: "R", tier: "60x", outdated: false },
        ],
        unsupported: [],
      }),
    ).toEqual([
      "Front camera: 8x and 16x lack some footage",
      "Rear camera: no 60x",
      "Rear camera: 8x lacks some footage",
    ]);
  });

  it("names cameras that timelapses can't show", () => {
    const coverage = {
      tripId: "t",
      expected: 6,
      missing: [],
      unsupported: ["Left mirror"],
    };
    expect(isComplete(coverage)).toBe(false);
    expect(describeMissing(coverage)).toEqual([
      "Left mirror camera: Trip Viewer can't make timelapses of it",
    ]);
  });

  it("has nothing to say about a complete trip", () => {
    expect(describeMissing({ tripId: "t", expected: 9, missing: [], unsupported: [] })).toEqual([]);
  });
});
