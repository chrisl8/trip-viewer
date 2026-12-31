import type {
  TimelapseTier,
  TripCoverage,
} from "../ipc/timelapse";
import { TIMELAPSE_CHANNELS } from "./timelapseChannels";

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
  for (const { code: channel, label: camera } of TIMELAPSE_CHANNELS) {
    const name = camera.toLowerCase();
    const label = `${camera} camera`;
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
