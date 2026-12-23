import type {
  TimelapseChannel,
  TimelapseTier,
  TripCoverage,
} from "../../ipc/timelapse";

const CAMERA_NAMES: Record<TimelapseChannel, string> = {
  F: "front",
  I: "interior",
  R: "rear",
};
const TIER_COUNT = 3;

/** One line per camera that would lose footage, e.g. "No front camera
 *  timelapse at all" or "Rear camera: no 16x or 60x". */
export function describeMissing(coverage: TripCoverage): string[] {
  const byChannel = new Map<TimelapseChannel, TimelapseTier[]>();
  for (const { channel, tier } of coverage.missing) {
    byChannel.set(channel, [...(byChannel.get(channel) ?? []), tier]);
  }
  return [...byChannel].map(([channel, tiers]) => {
    const name = CAMERA_NAMES[channel];
    if (tiers.length === TIER_COUNT) return `No ${name} camera timelapse at all`;
    return `${name[0].toUpperCase()}${name.slice(1)} camera: no ${tiers.join(" or ")}`;
  });
}
