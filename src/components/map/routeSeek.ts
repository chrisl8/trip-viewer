import type { GpsPoint } from "../../types/model";

type ScreenPoint = { x: number; y: number };

// Independent of the polyline stroke and map zoom.
const HIT_RADIUS_PX = 12;

/** Project the click onto the drawn route. At intersections, prefer the traversal
 * nearest the playhead. Each run is continuous under the map's display policy. */
export function routeSeekTime(
  runs: GpsPoint[][],
  click: ScreenPoint,
  project: (point: GpsPoint) => ScreenPoint,
  currentTime: number,
): number | null {
  let bestDistance = HIT_RADIUS_PX ** 2;
  let bestTime: number | null = null;
  for (const run of runs) {
    if (run.length < 2) continue;
    let a = project(run[0]);
    for (let i = 1; i < run.length; i++) {
      const b = project(run[i]);
      const dx = b.x - a.x;
      const dy = b.y - a.y;
      const length = dx * dx + dy * dy;
      const start = run[i - 1].tOffsetS;
      const end = run[i].tOffsetS;
      const fraction = Math.max(0, Math.min(1, length === 0
        ? (currentTime - start) / (end - start)
        : ((click.x - a.x) * dx + (click.y - a.y) * dy) / length));
      const distance = (a.x + fraction * dx - click.x) ** 2 +
        (a.y + fraction * dy - click.y) ** 2;
      const time = start + fraction * (end - start);
      const tied = Math.abs(distance - bestDistance) <= 1e-6;
      if (distance <= HIT_RADIUS_PX ** 2 &&
          (bestTime === null || (tied
            ? Math.abs(time - currentTime) < Math.abs(bestTime - currentTime)
            : distance < bestDistance))) {
        bestDistance = distance;
        bestTime = time;
      }
      a = b;
    }
  }
  return bestTime;
}
