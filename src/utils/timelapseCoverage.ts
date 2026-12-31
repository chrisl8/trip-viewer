import type {
  TimelapseChannel,
  TimelapseTier,
  TripCoverage,
} from "../ipc/timelapse";

const CAMERA_NAMES: Record<TimelapseChannel, string> = {
  F: "front",
  I: "interior",
  R: "rear",
};
const TIER_COUNT = 3;

/** Could the originals go without losing any camera or speed? */
export function isComplete(coverage: TripCoverage): boolean {
  return coverage.missing.length === 0 && coverage.unsupported.length === 0;
}

/** One line per camera and problem, e.g. "No front camera timelapse at
 *  all", "Rear camera: no 16x or 60x" or "Front camera: 8x lacks some
 *  footage". */
export function describeMissing(coverage: TripCoverage): string[] {
  const lines: string[] = [];
  for (const channel of ["F", "I", "R"] as const) {
    const name = CAMERA_NAMES[channel];
    const label = `${name[0].toUpperCase()}${name.slice(1)} camera`;
    const tiers = (outdated: boolean): TimelapseTier[] =>
      coverage.missing
        .filter((m) => m.channel === channel && m.outdated === outdated)
        .map((m) => m.tier);
    const absent = tiers(false);
    const outdated = tiers(true);
    if (absent.length === TIER_COUNT) {
      lines.push(`No ${name} camera timelapse at all`);
    } else if (absent.length > 0) {
      lines.push(`${label}: no ${absent.join(" or ")}`);
    }
    if (outdated.length > 0) {
      const verb = outdated.length === 1 ? "lacks" : "lack";
      lines.push(`${label}: ${outdated.join(" and ")} ${verb} some footage`);
    }
  }
  for (const camera of coverage.unsupported) {
    lines.push(`${camera} camera: Trip Viewer can't make timelapses of it`);
  }
  return lines;
}
