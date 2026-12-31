import { describe, expect, it } from "vitest";
import { channelLabel, channelsFor, compareChannels } from "./timelapseChannels";

const codes = (...kinds: string[]) =>
  channelsFor(kinds.map((cameraKind) => ({ cameraKind })) as never)
    .map((c) => c.code)
    .join(" ");

describe("timelapse channels", () => {
  it("offers only cameras the trips can have", () => {
    expect(codes()).toBe("F I R");
    expect(codes("wolfBox")).toBe("F I R");
    expect(codes("gm")).toBe("F R ML MR");
    expect(codes("gm", "wolfBox")).toBe("F I R ML MR");
  });

  it("puts the front first, as the master, and unknown codes last", () => {
    expect(["MR", "X", "R", "ML", "F"].sort(compareChannels)).toEqual([
      "F", "R", "ML", "MR", "X",
    ]);
    expect([channelLabel("ML"), channelLabel("X")]).toEqual(["Left mirror", "X"]);
  });
});
