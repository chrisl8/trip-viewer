import { expect, it } from "vitest";
import type { Segment, Trip } from "../types/model";
import { describeSource } from "./playbackDetails";

const segment = {
  id: "/home/someone/Videos/2026_01_02_030405_00_F.MP4",
  startTime: "2026-01-02T03:04:05",
  cameraKind: "viofo",
  channels: [
    {
      label: "Front",
      filePath: "/home/someone/Videos/2026_01_02_030405_00_F.MP4",
      width: 3840,
      height: 2160,
      fpsNum: 30000,
      fpsDen: 1001,
      codec: "hvc1",
    },
  ],
} as unknown as Segment;
const trip = { id: "t", segments: [segment] } as unknown as Trip;

it("describes the video without saying which trip it is", () => {
  expect(describeSource("original", trip, segment)).toBe(
    "Loading original clip 1 of 1 from viofo: Front hvc1 3840x2160 29.97 fps",
  );
  const hevc = { ...segment, channels: [{ ...segment.channels[0], codec: "unknown" }] };
  expect(describeSource("original", trip, hevc)).toContain("Front not H.264, probably HEVC, 3840x2160");
  expect(describeSource("8x", trip, segment)).toBe("Loading 8x timelapse from viofo: Front");
});
