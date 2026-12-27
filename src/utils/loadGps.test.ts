import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GpsProgress, GpsRequest } from "../ipc/gps";
import { useStore } from "../state/store";
import type { GpsPoint, Trip } from "../types/model";
import { allGpsRead, loadGps } from "./loadGps";

interface Read {
  requests: GpsRequest[];
  first: number;
  send: (progress: GpsProgress) => void;
  finish: () => void;
  fail: () => void;
}
const reads = vi.hoisted(() => [] as unknown[]) as Read[];

vi.mock("../ipc/gps", () => ({
  loadTripGps: () => Promise.resolve([]),
  readTripGps: (requests: GpsRequest[], first: number, send: Read["send"]) =>
    new Promise<void>((finish, fail) =>
      reads.push({ requests, first, send, finish, fail }),
    ),
}));

function trip(id: string): Trip {
  const segments = [1, 2].map((n) => ({
    id: `${id}-${n}`,
    gpsSupported: true,
    cameraKind: "wolfBox",
    channels: [{ label: "Front", filePath: `${id}${n}.mp4` }],
  }));
  return { id, archiveOnly: false, segments } as unknown as Trip;
}

const points = [{ lat: 1 }] as GpsPoint[];
const item = (filePath: string) => ({ filePath, points });
const flush = () => vi.advanceTimersByTimeAsync(1000);

describe("loadGps", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    reads.length = 0;
    useStore.setState({ gpsByFile: {} });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows each clip's GPS as it arrives", async () => {
    void loadGps(trip("a"));
    await flush();
    expect(reads[0].requests.map((r) => r.path)).toEqual(["a1.mp4", "a2.mp4"]);
    expect(useStore.getState().gpsProgress).toEqual({ done: 0, total: 2 });

    reads[0].send({ done: 1, total: 2, items: [item("a1.mp4")] });
    await flush();
    expect(useStore.getState().gpsProgress).toEqual({ done: 1, total: 2 });
    expect(useStore.getState().gpsByFile).toEqual({ "a1.mp4": points });
  });

  it("takes in messages that arrive after the read has finished", async () => {
    void loadGps(trip("a"));
    await flush();
    reads[0].finish();
    await flush();
    expect(useStore.getState().gpsProgress).toBeNull();
    reads[0].send({ done: 2, total: 2, items: [item("a2.mp4")] });
    await flush();
    expect(useStore.getState().gpsProgress).toBeNull();
    expect(useStore.getState().gpsByFile).toEqual({ "a2.mp4": points });
  });

  it("ignores progress of a trip that is no longer open", async () => {
    void loadGps(trip("a"));
    await flush();
    void loadGps(trip("b"));
    await flush();
    reads[0].send({ done: 2, total: 2, items: [item("a1.mp4")] });
    reads[0].finish();
    await flush();
    expect(useStore.getState().gpsProgress).toEqual({ done: 0, total: 2 });
    expect(useStore.getState().gpsByFile).toEqual({});
  });

  it("doesn't call a trip without GPS until every clip was read", async () => {
    const read = () => allGpsRead(trip("a"), useStore.getState().gpsByFile);
    expect(read()).toBe(false);
    void loadGps(trip("a"));
    await flush();
    reads[0].send({
      done: 1,
      total: 2,
      items: [{ filePath: "a1.mp4", points: [] }],
    });
    await flush();
    expect(read()).toBe(false);
    reads[0].send({ done: 2, total: 2, items: [item("a2.mp4")] });
    await flush();
    expect(read()).toBe(true);
  });

  it("stops waiting when the read fails, and keeps what arrived", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    void loadGps(trip("a"));
    await flush();
    reads[0].send({ done: 1, total: 2, items: [item("a1.mp4")] });
    reads[0].fail();
    await flush();
    expect(allGpsRead(trip("a"), useStore.getState().gpsByFile)).toBe(true);
    expect(useStore.getState().gpsByFile["a1.mp4"]).toEqual(points);
    expect(useStore.getState().gpsProgress).toBeNull();
  });
});
