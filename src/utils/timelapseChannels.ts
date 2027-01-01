import type { TimelapseChannel } from "../ipc/timelapse";
import {
  LABEL_FRONT,
  LABEL_INTERIOR,
  LABEL_LEFT_MIRROR,
  LABEL_REAR,
  LABEL_RIGHT_MIRROR,
  type Trip,
} from "../types/model";

/** Every camera a timelapse can show. The first one a trip has is the master,
 *  so the order must match `label_rank` in the Rust model. */
export const TIMELAPSE_CHANNELS: { code: TimelapseChannel; label: string }[] = [
  { code: "F", label: LABEL_FRONT },
  { code: "I", label: LABEL_INTERIOR },
  { code: "R", label: LABEL_REAR },
  { code: "ML", label: LABEL_LEFT_MIRROR },
  { code: "MR", label: LABEL_RIGHT_MIRROR },
];

/** Label of a channel code. An unknown code is shown as it is. */
export function channelLabel(code: string): string {
  return TIMELAPSE_CHANNELS.find((c) => c.code === code)?.label ?? code;
}

/** Sort order for channel codes, with unknown ones last. */
export function compareChannels(a: string, b: string): number {
  const rank = (code: string) => {
    const i = TIMELAPSE_CHANNELS.findIndex((c) => c.code === code);
    return i === -1 ? TIMELAPSE_CHANNELS.length : i;
  };
  return rank(a) - rank(b);
}

const isMirror = (code: string) => code === "ML" || code === "MR";

/** The cameras worth offering for these trips. Only GM's surround system has
 *  mirror cameras, and it has no interior one. */
export function channelsFor(trips: Pick<Trip, "cameraKind">[]) {
  const gm = trips.some((t) => t.cameraKind === "gm");
  const other = trips.length === 0 || trips.some((t) => t.cameraKind !== "gm");
  return TIMELAPSE_CHANNELS.filter(({ code }) =>
    isMirror(code) ? gm : code === "I" ? other : true,
  );
}
