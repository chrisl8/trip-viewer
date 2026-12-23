import { describe, expect, it } from "vitest";
import { describeMissing } from "./timelapseCoverage";

describe("describeMissing", () => {
  it("separates cameras lost entirely from ones missing a speed", () => {
    expect(
      describeMissing({
        tripId: "t",
        expected: 9,
        missing: [
          { channel: "F", tier: "8x" },
          { channel: "F", tier: "16x" },
          { channel: "F", tier: "60x" },
          { channel: "R", tier: "16x" },
          { channel: "R", tier: "60x" },
        ],
      }),
    ).toEqual([
      "No front camera timelapse at all",
      "Rear camera: no 16x or 60x",
    ]);
  });

  it("has nothing to say about a complete trip", () => {
    expect(describeMissing({ tripId: "t", expected: 9, missing: [] })).toEqual([]);
  });
});
