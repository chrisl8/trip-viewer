import { describe, expect, it } from "vitest";
import type { AviOriginal } from "../ipc/library";
import { avisToRemake, removableAvis } from "./aviOriginals";

const avi = (name: string, video: string | null, tooShort = false): AviOriginal => ({
  name,
  sizeBytes: 1,
  video,
  tooShort,
});
const good = avi("a.avi", "a.mp4");
const short = avi("b.avi", "b.mp4", true);
const none = avi("c.avi", null);

describe("AVI originals", () => {
  it("never offers to remove an AVI whose video is too short or missing", () => {
    expect(removableAvis([good, short, none])).toEqual([good]);
  });

  it("also tries AVIs without a video", () => {
    expect(avisToRemake([good, short, none])).toEqual([short, none]);
    // So that the user can see again why they have none.
    expect(avisToRemake([good, none])).toEqual([none]);
    expect(avisToRemake([good])).toEqual([]);
  });
});
