import { describe, expect, it } from "vitest";
import { hasSurroundView, SURROUND_GAP, surroundSizes } from "./surroundLayout";

describe("surround view", () => {
  it("needs exactly the four cameras", () => {
    const all = ["Front", "Rear", "Left mirror", "Right mirror"];
    expect(hasSurroundView(all)).toBe(true);
    expect(hasSurroundView(all.slice(1))).toBe(false);
    expect(hasSurroundView([...all.slice(1), "Interior"])).toBe(false);
    expect(hasSurroundView([...all, "Interior"])).toBe(false);
  });

  it.each([
    [1186, 555],
    [1920, 1080],
    [600, 900],
  ])("fills %i x %i as far as the pictures' shape allows", (w, h) => {
    const s = surroundSizes(w, h);
    const width = s.middle + 2 * s.mirror + 2 * SURROUND_GAP;
    expect(width).toBeLessThanOrEqual(w + 0.01);
    expect(s.mirrorHeight).toBeLessThanOrEqual(h + 0.01);
    expect(Math.min(w - width, h - s.mirrorHeight)).toBeCloseTo(0);
    expect(s.middle / s.row).toBeCloseTo(16 / 9);
    expect(s.mirrorHeight / s.mirror).toBeCloseTo(16 / 9);
  });

  it("copes with no space", () => {
    expect(surroundSizes(0, 0).middle).toBe(0);
  });
});
