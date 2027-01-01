import { expect, it } from "vitest";
import type { GpsPoint, Trip } from "../../types/model";
import { seekTripTime } from "../../utils/tripTime";
import { routeRunsForCamera } from "./routeContinuity";
import { routeSeekTime } from "./routeSeek";

function point(time: number, x: number, y = 0): GpsPoint {
  return { tOffsetS: time, lat: y, lon: x, speedMps: 1, headingDeg: 0, altitudeM: 0, fixOk: true };
}

const project = (point: GpsPoint) => ({ x: point.lon * 100, y: point.lat * 100 });
const trip = { segments: [{ id: "a", durationS: 10 }, { id: "b", durationS: 10 }] } as Trip;

it("routes the same map position through Original and variable-speed timelapse", () => {
  const time = routeSeekTime([[point(9, 0), point(11, 1)]], { x: 75, y: 1 }, project, 0);
  expect(time).toBe(10.5);
  expect(seekTripTime(time!, trip, "original", null))
    .toEqual({ mode: "original", activeSegmentId: "b", segmentLocalTime: 0.5 });
  expect(seekTripTime(10, trip, "original", null))
    .toEqual({ mode: "original", activeSegmentId: "b", segmentLocalTime: 0 });
  expect(seekTripTime(time!, trip, "16x", [
    { concatStart: 0, concatEnd: 10, rate: 16 },
    { concatStart: 10, concatEnd: 20, rate: 1 },
  ])).toEqual({ mode: "tiered", fileTime: 1.125, virtualActiveSegmentId: "b" });
});

it("uses the saved curve for an archive-only trip", () => {
  const archived = { ...trip, segments: [] };
  const time = routeSeekTime([[point(11, 0), point(13, 1)]], { x: 50, y: 0 }, project, 0);
  const curve = [{ concatStart: 0, concatEnd: 24, rate: 8 }];
  expect(seekTripTime(time!, archived, "8x", curve))
    .toEqual({ mode: "tiered", fileTime: 1.5, virtualActiveSegmentId: null });
  expect(seekTripTime(100, archived, "8x", curve))
    .toEqual({ mode: "tiered", fileTime: 3, virtualActiveSegmentId: null });
  expect(seekTripTime(time!, archived, "original", curve)).toBeNull();
  expect(seekTripTime(time!, archived, "8x", null)).toBeNull();
});

it("only seeks on route runs drawn for the camera, not across gaps or invalid fixes", () => {
  const points = [point(0, 0), point(1, 1), point(50, 2), point(51, 3),
    { ...point(52, 4), fixOk: false }, point(53, 5), point(54, 6)];
  const viofo = routeRunsForCamera(points, "viofo");
  expect(routeSeekTime(viofo, { x: 150, y: 0 }, project, 0)).toBeNull();
  expect(routeSeekTime(viofo, { x: 400, y: 0 }, project, 0)).toBeNull();
  expect(routeSeekTime(viofo, { x: 50, y: 13 }, project, 0)).toBeNull();
  expect(routeSeekTime(routeRunsForCamera(points, "generic"), { x: 150, y: 0 }, project, 0)).toBe(25.5);
});

it("prefers the traversal closest to the playhead at overlaps", () => {
  const runs = [[point(0, 0, 0), point(2, 1, 1)], [point(20, 1, 0), point(22, 0, 1)]];
  expect(routeSeekTime(runs, { x: 50, y: 50 }, project, 20)).toBe(21);
  expect(routeSeekTime(runs, { x: 50, y: 50 }, project, 0)).toBe(1);
});

it("handles a stationary route and clicks near the route endpoint", () => {
  expect(routeSeekTime([[point(2, 1), point(4, 1)]], { x: 100, y: 0 }, project, 3)).toBe(3);
  expect(routeSeekTime([[point(2, 0), point(4, 1)]], { x: -1, y: 0 }, project, 3)).toBe(2);
  expect(routeSeekTime([[point(2, 0)]], { x: 0, y: 0 }, project, 3)).toBeNull();
});

it("uses the same pixel tolerance at different zoom levels", () => {
  const runs = [[point(4, 0), point(6, 1)]];
  for (const scale of [50, 500]) {
    const project = (point: GpsPoint) => ({ x: point.lon * scale, y: 0 });
    expect(routeSeekTime(runs, { x: scale / 2, y: 12 }, project, 0)).toBe(5);
    expect(routeSeekTime(runs, { x: scale / 2, y: 13 }, project, 0)).toBeNull();
  }
});

it("chooses a nearer parallel route even when the playhead is on the other one", () => {
  const runs = [[point(0, 0), point(2, 1)], [point(20, 0, 0.1), point(22, 1, 0.1)]];
  expect(routeSeekTime(runs, { x: 50, y: 7 }, project, 1)).toBe(21);
});
