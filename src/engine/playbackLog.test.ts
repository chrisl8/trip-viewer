import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  addSample,
  clearPlaybackLog,
  formatPlaybackLog,
  logPlayback,
  noteClock,
  resetClock,
  type ChannelSample,
} from "./playbackLog";

beforeEach(() => {
  vi.useFakeTimers();
  clearPlaybackLog();
});
afterEach(() => vi.useRealTimers());

function camera(change: Partial<ChannelSample> = {}): ChannelSample {
  return {
    label: "Front",
    time: 10,
    moved: 1,
    expected: 1,
    drift: null,
    still: null,
    frames: 30,
    dropped: 0,
    ...change,
  };
}

function second(...channels: ChannelSample[]) {
  vi.advanceTimersByTime(1000);
  addSample({ at: performance.now(), interval: 1, channels });
}

describe("playback log", () => {
  it("combines normal seconds and lists the odd ones", () => {
    for (let i = 0; i < 5; i++) second(camera(), camera({ label: "Rear", drift: -0.04 }));
    second(camera({ moved: 0, frames: 0 }), camera({ label: "Rear", drift: 1.2 }));
    second(camera());
    const lines = formatPlaybackLog().split("\n");
    expect(lines).toHaveLength(3);
    expect(lines[0]).toContain("Playing normally, cameras within 40 ms");
    expect(lines[1]).toContain("Front 10.00 (moved 0.00 of 1.00 s, 0 frames)");
    expect(lines[1]).toContain("+1200 ms off");
  });

  it("notices a frozen picture whose position moves on", () => {
    second(camera({ frames: 0 }));
    expect(formatPlaybackLog()).toContain("0 frames");
  });

  it("doesn't call a camera without footage stuck", () => {
    second(camera(), camera({ label: "Rear", moved: 0, frames: 0, still: "ended" }));
    expect(formatPlaybackLog()).toContain("Playing normally");
  });

  it("reports time going back, but not after a seek", () => {
    noteClock(5, "frame");
    noteClock(4.95, "timeupdate");
    noteClock(4, "frame");
    resetClock();
    noteClock(1, "seeked");
    expect(formatPlaybackLog()).toBe(
      "00:00 Playback time went back 0.95 s, from 4.95 (timeupdate) to 4.00 (frame)",
    );
  });

  it("counts an event that repeats quickly", () => {
    for (let i = 0; i < 4; i++) logPlayback(`Seek to ${i}`, "seek");
    vi.advanceTimersByTime(2000);
    logPlayback("Seek to 9", "seek");
    expect(formatPlaybackLog()).toBe("00:00 Seek to 3 (4 times)\n00:02 Seek to 9");
  });

  it("drops the oldest lines to stay under the limit", () => {
    for (let i = 0; i < 700; i++) logPlayback(`Event ${i}`);
    const text = formatPlaybackLog(200);
    expect(text.length).toBeLessThan(250);
    expect(text).toMatch(/^\(\d+ older lines left out\)/);
    expect(text).toContain("Event 699");
  });
});
