import { expect, it } from "vitest";
import { constrainZoom, NORMAL_VIEW, zoomAt } from "./pausedZoom";

it("keeps the pixel under the wheel anchor in place while zooming", () => {
  const view = zoomAt(NORMAL_VIEW, 2, { x: 20, y: 10 }, 200, 100);
  expect(view).toEqual({ scale: 2, x: -20, y: -10 });
  expect(20 * view.scale + view.x).toBe(20);
});

it("keeps the same anchor when zooming an already panned image", () => {
  const before = { scale: 2, x: -10, y: 5 };
  const anchor = { x: 20, y: 10 };
  const after = zoomAt(before, 1.5, anchor, 200, 100);
  const imageX = (anchor.x - before.x) / before.scale;
  const imageY = (anchor.y - before.y) / before.scale;
  expect(imageX * after.scale + after.x).toBeCloseTo(anchor.x);
  expect(imageY * after.scale + after.y).toBeCloseTo(anchor.y);
});

it("limits panning using the actual letterboxed picture", () => {
  expect(constrainZoom({ scale: 2, x: 500, y: -500 }, 200, 200, 200, 100))
    .toEqual({ scale: 2, x: 100, y: -0 });
});

it("keeps a pillarboxed portrait centered until it fills the viewport width", () => {
  const view = constrainZoom({ scale: 3, x: 500, y: 500 }, 200, 100, 100, 200);
  expect(view).toEqual({ scale: 3, x: 0, y: 100 });
});

it("caps zoom at eight times and keeps the image bounded", () => {
  expect(constrainZoom({ scale: 99, x: 0, y: 0 }, 100, 100).scale).toBe(8);
  expect(zoomAt(NORMAL_VIEW, 100, { x: 0, y: 0 }, 100, 100).scale).toBe(8);
});

it("returns to the centered view at normal size", () => {
  const view = zoomAt({ scale: 4, x: 100, y: 100 }, 0.1, { x: 20, y: 10 }, 200, 100);
  expect(view.scale).toBe(1);
  expect(view.x).toBeCloseTo(0);
  expect(view.y).toBeCloseTo(0);
});

it("reconstrains panning after a viewport resize", () => {
  expect(constrainZoom({ scale: 2, x: 90, y: 50 }, 100, 50, 200, 100))
    .toEqual({ scale: 2, x: 50, y: 25 });
});

it("keeps an unmeasured video in its normal view", () => {
  expect(constrainZoom({ scale: 2, x: 100, y: 100 }, 0, 100)).toEqual(NORMAL_VIEW);
  expect(constrainZoom({ scale: 2, x: 100, y: 100 }, 200, 100, 0, 0)).toEqual(NORMAL_VIEW);
});

it("does not return an invalid transform for non-finite view values", () => {
  const view = constrainZoom({ scale: NaN, x: Infinity, y: NaN }, 200, 100);
  expect(view).toEqual(NORMAL_VIEW);
});
