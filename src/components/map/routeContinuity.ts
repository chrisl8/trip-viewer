import type { CameraKind, GpsPoint } from "../../types/model";

export function validRoutePoint(p: GpsPoint): boolean {
  return (
    p.fixOk &&
    Number.isFinite(p.tOffsetS) &&
    p.tOffsetS >= 0 &&
    Number.isFinite(p.lat) &&
    Math.abs(p.lat) <= 90 &&
    Number.isFinite(p.lon) &&
    Math.abs(p.lon) <= 180
  );
}
export function connectedRoutePoints(a: GpsPoint, b: GpsPoint, maxGapS = 2): boolean {
  // Match the GPS interpolator: never invent a position across a missing fix.
  const dt = b.tOffsetS - a.tOffsetS;
  return (
    validRoutePoint(a) &&
    validRoutePoint(b) &&
    dt > 0 &&
    dt <= maxGapS &&
    Math.abs(a.lon - b.lon) <= 180
  );
}
export function routeRuns(points: GpsPoint[], maxGapS = 2): GpsPoint[][] {
  const runs: GpsPoint[][] = [];
  let run: GpsPoint[] = [];
  for (const p of points) {
    if (!validRoutePoint(p)) {
      run = [];
      continue;
    }
    if (!run.length || !connectedRoutePoints(run[run.length - 1], p, maxGapS)) {
      run = [];
      runs.push(run);
    }
    run.push(p);
  }
  return runs;
}

export function routeRunsForCamera(points: GpsPoint[], kind: CameraKind): GpsPoint[][] {
  // The two-second continuity policy was introduced for VIOFO observations.
  // Other upstream decoders have no validated shared sampling cadence. Keep
  // their sparse valid tracks connected without weakening invalid-fix checks.
  return routeRuns(points, kind === "viofo" ? 2 : Infinity);
}
