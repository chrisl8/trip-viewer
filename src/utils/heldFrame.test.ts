import { describe, expect, it } from "vitest";
import { heldFrameSize } from "./heldFrame";

const UHD = { width: 3840, height: 2160 };

describe("heldFrameSize", () => {
  it("draws only as large as the panel shows it", () => {
    expect(heldFrameSize(UHD, { width: 640, height: 640 }, 1)).toEqual({ width: 640, height: 360 });
    expect(heldFrameSize(UHD, { width: 640, height: 640 }, 2)).toEqual({ width: 1280, height: 720 });
  });

  it("never draws larger than the video", () => {
    expect(heldFrameSize({ width: 640, height: 360 }, { width: 1920, height: 1080 }, 2)).toEqual({
      width: 640,
      height: 360,
    });
  });
});
