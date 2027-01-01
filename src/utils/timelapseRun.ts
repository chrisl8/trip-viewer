import type {
  TimelapseChannel,
  TimelapseJobRow,
  TimelapseJobScope,
  TimelapseProgressEvent,
  TimelapseTier,
} from "../ipc/timelapse";
import type { Trip } from "../types/model";
import { channelLabel, TIMELAPSE_CHANNELS } from "./timelapseChannels";

export interface TripRunAction {
  label: string;
  hint: string;
  /** Null when there is nothing to run; `hint` says why. */
  scope: TimelapseJobScope | null;
}

/** What the button next to a trip does with the current selection. It never
 *  encodes a finished timelapse again unless its label says "Rebuild". */
export function tripRunAction(
  trip: Pick<Trip, "archiveOnly" | "segments">,
  jobs: Pick<TimelapseJobRow, "tier" | "channel" | "status">[],
  tiers: ReadonlySet<TimelapseTier>,
  channels: ReadonlySet<TimelapseChannel>,
  scope: TimelapseJobScope,
): TripRunAction {
  const labels = new Set(
    trip.segments.flatMap((s) => s.channels.map((c) => c.label)),
  );
  if (trip.archiveOnly || labels.size === 0) {
    return {
      label: "Create",
      hint: "The original clips of this trip are gone",
      scope: null,
    };
  }
  // Without any label we know, let the encoder find out.
  const known = TIMELAPSE_CHANNELS.some((c) => labels.has(c.label));
  const wanted = [...channels].filter(
    (c) => !known || labels.has(channelLabel(c)),
  );
  if (wanted.length === 0) {
    return {
      label: "Create",
      hint: "This trip has no clips from the selected cameras",
      scope: null,
    };
  }

  const statuses = [...tiers].flatMap((tier) =>
    wanted.map(
      (channel) =>
        jobs.find((j) => j.tier === tier && j.channel === channel)?.status,
    ),
  );
  const done = statuses.filter((s) => s === "done").length;
  if (scope === "failedOnly") {
    const failed = statuses.includes("failed");
    return {
      label: "Retry failed",
      hint: failed
        ? "Try the failed timelapses of this trip again"
        : "No failed timelapses in this selection",
      scope: failed ? "failedOnly" : null,
    };
  }
  if (scope === "newOnly" && done < statuses.length) {
    return done === 0
      ? {
          label: "Create",
          hint: "Create the selected timelapses for this trip only",
          scope: "newOnly",
        }
      : {
          label: "Create missing",
          hint: "Create the selected timelapses this trip doesn't have yet. Finished ones are kept.",
          scope: "newOnly",
        };
  }
  // The app never replaces these, so don't offer it.
  if (done > 0 && trip.segments.some((s) => s.isTombstone)) {
    return done < statuses.length
      ? {
          label: "Create missing",
          hint: "Some original clips of this trip are deleted, so its finished timelapses are kept. This creates the others from the clips that are left.",
          scope: "newOnly",
        }
      : {
          label: "Rebuild",
          hint: "Some original clips of this trip are deleted. Its timelapses may be the only copy, so they can't be rebuilt.",
          scope: null,
        };
  }
  return {
    label: "Rebuild",
    hint: "Encode all selected timelapses of this trip again, including finished ones",
    scope: "rebuildAll",
  };
}

/** Jobs finished so far, counting part of the ones still running. */
export function processedJobs(p: TimelapseProgressEvent): number {
  return p.done + p.failed + p.inProgress;
}

/** Whole percent, which only reaches 100 when every job has ended. */
export function progressPercent(p: TimelapseProgressEvent | null): number {
  if (!p || p.total === 0) return 0;
  if (p.done + p.failed >= p.total) return 100;
  return Math.min(99, Math.floor((processedJobs(p) / p.total) * 100));
}
