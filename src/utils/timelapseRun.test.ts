import { describe, expect, it } from "vitest";
import type { TimelapseChannel, TimelapseTier } from "../ipc/timelapse";
import type { Trip } from "../types/model";
import { progressPercent, tripRunAction } from "./timelapseRun";

const trip = (...labels: string[]) =>
  ({ segments: [{ channels: labels.map((label) => ({ label })) }] }) as Trip;
const job = (tier: string, channel: string, status: "done" | "failed") => ({
  tier,
  channel,
  status,
});
const tiers = new Set<TimelapseTier>(["8x", "60x"]);
const all = new Set<TimelapseChannel>(["F", "I", "R"]);

describe("tripRunAction", () => {
  it("creates only what is missing", () => {
    const t = trip("Front", "Rear");
    expect(tripRunAction(t, [], tiers, all, "newOnly")).toMatchObject({
      label: "Create",
      scope: "newOnly",
    });
    const some = [job("8x", "F", "done"), job("8x", "R", "failed")];
    expect(tripRunAction(t, some, tiers, all, "newOnly")).toMatchObject({
      label: "Create missing",
      scope: "newOnly",
    });
  });

  it("offers a rebuild once every recorded camera is finished", () => {
    const jobs = [
      job("8x", "F", "done"),
      job("60x", "F", "done"),
      // This camera doesn't record these, so they never succeed.
      job("8x", "R", "failed"),
      job("60x", "R", "failed"),
    ];
    expect(
      tripRunAction(trip("Front"), jobs, tiers, all, "newOnly"),
    ).toMatchObject({ label: "Rebuild", scope: "rebuildAll" });
  });

  it("follows the other scopes", () => {
    const t = trip("Front");
    expect(tripRunAction(t, [], tiers, all, "rebuildAll").scope).toBe(
      "rebuildAll",
    );
    expect(tripRunAction(t, [], tiers, all, "failedOnly").scope).toBeNull();
    expect(
      tripRunAction(t, [job("8x", "F", "failed")], tiers, all, "failedOnly")
        .scope,
    ).toBe("failedOnly");
  });

  it("never replaces what may be the only copy", () => {
    const t = trip("Front");
    t.segments.push({ channels: [], isTombstone: true } as never);
    const one = [job("8x", "F", "done")];
    const both = [...one, job("60x", "F", "done")];
    expect(tripRunAction(t, one, tiers, all, "rebuildAll").scope).toBe("newOnly");
    expect(tripRunAction(t, both, tiers, all, "rebuildAll").scope).toBeNull();
    expect(tripRunAction(t, both, tiers, all, "newOnly").scope).toBeNull();
  });

  it("has nothing to do without footage", () => {
    const gone = { segments: [], archiveOnly: true } as unknown as Trip;
    expect(tripRunAction(gone, [], tiers, all, "newOnly").scope).toBeNull();
    const rear = new Set<TimelapseChannel>(["R"]);
    expect(
      tripRunAction(trip("Front"), [], tiers, rear, "newOnly").scope,
    ).toBeNull();
    // Unknown labels are left to the encoder.
    expect(
      tripRunAction(trip("Channel A"), [], tiers, rear, "newOnly").scope,
    ).toBe("newOnly");
  });
});

describe("progressPercent", () => {
  const p = (done: number, failed: number, inProgress: number) =>
    progressPercent({
      total: 9,
      done,
      failed,
      cpuRetries: 0,
      inProgress,
      currentTripId: null,
      currentTier: null,
      currentChannel: null,
    });

  it("moves within a job and ends at 100 only when all have ended", () => {
    expect(progressPercent(null)).toBe(0);
    expect(p(0, 0, 0.5)).toBe(5);
    expect(p(8, 0, 1)).toBe(99);
    expect(p(8, 1, 0)).toBe(100);
  });
});
