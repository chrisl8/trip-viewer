import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "../state/store";
import { clearPlaybackLog, formatPlaybackLog } from "./playbackLog";
import { SyncEngine } from "./SyncEngine";

vi.hoisted(() => {
  vi.stubGlobal("navigator", { userAgent: "Linux" });
});

// Model play() changing the media state immediately while its Promise waits
// for the decoder. Pause can happen before that Promise settles.
class FakeVideo extends EventTarget {
  paused = true;
  ended = false;
  readyState = 4;
  duration = 300;
  currentTime = 0;
  playbackRate = 1;
  seeking = false;
  play = vi.fn(() => {
    this.paused = false;
    return this.pendingPlay ?? Promise.resolve();
  });
  pause = vi.fn(() => {
    this.paused = true;
    this.dispatchEvent(new Event("pause"));
  });
  pendingPlay: Promise<void> | null = null;

  asMedia(): HTMLVideoElement {
    return this as unknown as HTMLVideoElement;
  }
}

function deferredPlay(video: FakeVideo) {
  let resolve!: () => void;
  let reject!: (error: Error) => void;
  video.pendingPlay = new Promise<void>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { resolve, reject };
}

const engines: SyncEngine[] = [];

function engineFor(master: FakeVideo, slaves: FakeVideo[] = []) {
  const engine = new SyncEngine(
    master.asMedia(),
    slaves.map((video) => video.asMedia()),
  );
  engines.push(engine);
  return engine;
}

beforeEach(() => {
  vi.useFakeTimers();
  useStore.setState({ isPlaying: false, speed: 1, error: null });
});

afterEach(() => {
  for (const engine of engines.splice(0)) engine.dispose();
  vi.useRealTimers();
});

describe("SyncEngine playback lifecycle", () => {
  it("starts all cameras without waiting for the master's play Promise", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const pending = deferredPlay(master);
    const playback = engineFor(master, [slave]).play();

    await vi.advanceTimersByTimeAsync(0);
    expect(master.play).toHaveBeenCalledOnce();
    expect(slave.play).toHaveBeenCalledOnce();
    pending.resolve();
    await playback;
  });

  it("does not kick a three-second startup before play resolves", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const pending = deferredPlay(master);
    const playback = engineFor(master, [slave]).play();

    await vi.advanceTimersByTimeAsync(3000);
    expect(master.play).toHaveBeenCalledOnce();
    expect(slave.play).toHaveBeenCalledOnce();
    expect(master.pause).not.toHaveBeenCalled();
    expect(slave.pause).not.toHaveBeenCalled();
    expect(useStore.getState().isPlaying).toBe(true);
    pending.resolve();
    await playback;
    expect(useStore.getState().error).toBeNull();

    const log = vi.spyOn(console, "warn").mockImplementation(() => {});
    await vi.advanceTimersByTimeAsync(4000);
    expect(master.pause).toHaveBeenCalled();
    log.mockRestore();
  });

  it("keeps Pause authoritative while the master is still starting", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const pending = deferredPlay(master);
    const engine = engineFor(master, [slave]);
    const playback = engine.play();
    await vi.advanceTimersByTimeAsync(0);
    engine.pause();
    pending.resolve();
    await playback;

    expect(useStore.getState().isPlaying).toBe(false);
    expect(master.paused).toBe(true);
    expect(slave.paused).toBe(true);
  });

  it("ignores a rejected play from a disposed source", async () => {
    const master = new FakeVideo();
    const pending = deferredPlay(master);
    const engine = engineFor(master);
    const playback = engine.play();
    await vi.advanceTimersByTimeAsync(0);
    engine.dispose();
    useStore.setState({ isPlaying: false, error: null });
    pending.reject(new Error("old source failed"));
    await playback;

    expect(useStore.getState().error).toBeNull();
    expect(useStore.getState().isPlaying).toBe(false);
  });

  it("stops a disposed source without overwriting the next source's state", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = engineFor(master, [slave]);
    await engine.play();
    useStore.setState({ isPlaying: true });
    engine.dispose();

    expect(master.paused).toBe(true);
    expect(slave.paused).toBe(true);
    expect(useStore.getState().isPlaying).toBe(true);
    await engine.play();
    expect(master.paused).toBe(true);
    expect(slave.paused).toBe(true);
  });

  it("stops the other channels if the master cannot start", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const pending = deferredPlay(master);
    const engine = engineFor(master, [slave]);
    const playback = engine.play();
    await vi.advanceTimersByTimeAsync(0);
    pending.reject(new DOMException("start interrupted", "AbortError"));
    await playback;

    expect(master.paused).toBe(true);
    expect(slave.paused).toBe(true);
    expect(useStore.getState().isPlaying).toBe(false);
  });

  it("continues the master when a slave's play rejects", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    slave.play.mockImplementation(() => Promise.reject(new Error("slave failed")));
    await engineFor(master, [slave]).play();

    expect(master.paused).toBe(false);
    expect(useStore.getState().isPlaying).toBe(true);
    expect(useStore.getState().error).toBeNull();
  });

  it("waits for every pending seek before starting the cameras", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    master.seeking = true;
    slave.seeking = true;
    const playback = engineFor(master, [slave]).play();
    await vi.advanceTimersByTimeAsync(0);
    expect(master.play).not.toHaveBeenCalled();
    master.seeking = false;
    master.dispatchEvent(new Event("seeked"));
    await vi.advanceTimersByTimeAsync(0);
    expect(slave.play).not.toHaveBeenCalled();
    slave.seeking = false;
    slave.dispatchEvent(new Event("seeked"));
    await playback;

    expect(master.play).toHaveBeenCalledOnce();
    expect(slave.play).toHaveBeenCalledOnce();
  });

  it("cancels a seek wait when Pause supersedes Play", async () => {
    const master = new FakeVideo();
    master.seeking = true;
    const engine = engineFor(master);
    const timerCount = vi.getTimerCount();
    const playback = engine.play();
    engine.pause();
    await playback;
    master.seeking = false;
    master.dispatchEvent(new Event("seeked"));
    await vi.advanceTimersByTimeAsync(5000);

    expect(master.play).not.toHaveBeenCalled();
    expect(useStore.getState().isPlaying).toBe(false);
    expect(vi.getTimerCount()).toBe(timerCount);
  });

  it("does not wait forever for a seeking slave", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    slave.seeking = true;
    const playback = engineFor(master, [slave]).play();
    await vi.advanceTimersByTimeAsync(5000);
    await playback;

    expect(master.play).toHaveBeenCalledOnce();
    expect(slave.play).not.toHaveBeenCalled();
    expect(useStore.getState().isPlaying).toBe(true);
  });

  it("keeps a newer Play authoritative when an older start rejects", async () => {
    const master = new FakeVideo();
    const pending = deferredPlay(master);
    const engine = engineFor(master);
    const first = engine.play();
    await vi.advanceTimersByTimeAsync(0);
    master.pendingPlay = null;
    await engine.play();
    pending.reject(new Error("superseded start"));
    await first;

    expect(master.paused).toBe(false);
    expect(useStore.getState().isPlaying).toBe(true);
    expect(useStore.getState().error).toBeNull();
  });

  it("does not start a camera held in a timelapse coverage gap", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = new SyncEngine(
      master.asMedia(),
      [slave.asMedia()],
      ["Rear"],
      [{ concatStart: 0, concatEnd: 100, rate: 10 }],
      [[{ concatStart: 50, concatEnd: 100, rate: 10 }]],
    );
    engines.push(engine);
    await engine.play();

    expect(master.play).toHaveBeenCalledOnce();
    expect(slave.play).not.toHaveBeenCalled();
    expect(useStore.getState().gappedChannels.Rear).toBe(true);
  });


  it.each([1, 2, 3, 4])("starts %i channels and pauses them together", async (count) => {
    const cameras = Array.from({ length: count }, () => new FakeVideo());
    const engine = engineFor(cameras[0], cameras.slice(1));
    await engine.play();
    for (const camera of cameras) expect(camera.paused).toBe(false);
    engine.pause();
    for (const camera of cameras) expect(camera.paused).toBe(true);
    expect(useStore.getState().isPlaying).toBe(false);
  });

  it("does not revive slaves after a cancelled pause-guard restart", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = engineFor(master, [slave]);
    await engine.play();
    const pending = deferredPlay(master);
    master.pause();
    await vi.advanceTimersByTimeAsync(0);
    engine.pause();
    pending.resolve();
    await vi.advanceTimersByTimeAsync(0);

    expect(master.paused).toBe(true);
    expect(slave.paused).toBe(true);
    expect(useStore.getState().isPlaying).toBe(false);
  });


  it("ignores a successful start after its source is disposed", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const pending = deferredPlay(master);
    const engine = engineFor(master, [slave]);
    const playback = engine.play();
    await vi.advanceTimersByTimeAsync(0);
    engine.dispose();
    useStore.setState({ isPlaying: false });
    pending.resolve();
    await playback;

    expect(master.paused).toBe(true);
    expect(slave.paused).toBe(true);
    expect(useStore.getState().isPlaying).toBe(false);
  });

  it("reports a master seek timeout without starting any cameras", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const master = new FakeVideo();
    const slave = new FakeVideo();
    master.seeking = true;
    const playback = engineFor(master, [slave]).play();
    await vi.advanceTimersByTimeAsync(5000);
    await playback;

    expect(master.play).not.toHaveBeenCalled();
    expect(slave.play).not.toHaveBeenCalled();
    expect(useStore.getState().isPlaying).toBe(false);
    expect(useStore.getState().error).toBe("Video seek did not complete");
    log.mockRestore();
  });


  it("keeps a tier seek from bypassing a pending Play barrier", async () => {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = new SyncEngine(
      master.asMedia(),
      [slave.asMedia()],
      ["Rear"],
      [{ concatStart: 0, concatEnd: 100, rate: 10 }],
      [[{ concatStart: 50, concatEnd: 100, rate: 10 }]],
    );
    engines.push(engine);
    master.seeking = true;
    const playback = engine.play();
    engine.seek(6);
    expect(slave.play).not.toHaveBeenCalled();
    master.seeking = false;
    master.dispatchEvent(new Event("seeked"));
    await playback;
    expect(master.play).toHaveBeenCalledOnce();
    expect(slave.play).toHaveBeenCalledOnce();
  });

});

describe("SyncEngine with a camera whose clip is shorter", () => {
  // Like a browser: playing from the end starts again at 0:00.
  function shortClip(duration: number) {
    const video = new FakeVideo();
    video.duration = duration;
    let time = 0;
    Object.defineProperty(video, "currentTime", {
      get: () => time,
      set: (t: number) => {
        time = Math.min(t, duration);
        video.ended = time >= duration;
      },
    });
    video.play = vi.fn(() => {
      if (video.ended) video.currentTime = 0;
      video.paused = false;
      return Promise.resolve();
    });
    return video;
  }

  it("leaves it on its last frame when playing past its end", async () => {
    const master = new FakeVideo();
    const rear = shortClip(15);
    const engine = engineFor(master, [rear]);
    engine.seek(30);
    await engine.play();
    await vi.advanceTimersByTimeAsync(5000);
    expect(master.paused).toBe(false);
    expect(rear.play).not.toHaveBeenCalled();
    expect(rear.currentTime).toBe(15);
  });

  it("leaves it there when a seek stops a frame short of the end", async () => {
    const master = new FakeVideo();
    const rear = shortClip(15);
    const engine = engineFor(master, [rear]);
    engine.seek(30);
    rear.currentTime = 14.97;
    await engine.play();
    await vi.advanceTimersByTimeAsync(5000);
    expect(rear.play).not.toHaveBeenCalled();
  });

  it("starts it again right away when jumping back into its clip", async () => {
    const master = new FakeVideo();
    const rear = shortClip(15);
    const engine = engineFor(master, [rear]);
    engine.seek(30);
    await engine.play();
    engine.seek(5);
    expect(rear.paused).toBe(false);
    expect(rear.currentTime).toBe(5);
  });

  it("puts it back on its last frame if the browser restarts it", async () => {
    const master = new FakeVideo();
    const rear = shortClip(15);
    const engine = engineFor(master, [rear]);
    engine.seek(30);
    await engine.play();
    rear.currentTime = 0.4;
    rear.paused = false;
    await vi.advanceTimersByTimeAsync(3000);
    expect(rear.currentTime).toBe(15);
  });

  it("rejoins the master if it ended slightly early", async () => {
    const master = new FakeVideo();
    const rear = shortClip(15);
    const engine = engineFor(master, [rear]);
    master.currentTime = 14.5;
    rear.currentTime = 15;
    await engine.play();
    expect(rear.paused).toBe(false);
    expect(rear.currentTime).toBe(14.5);
  });

  it("sends every camera to the start when playing again after the end", async () => {
    const master = shortClip(20);
    const longer = shortClip(21);
    const shorter = shortClip(19);
    const engine = engineFor(master, [longer, shorter]);
    master.currentTime = 20;
    longer.currentTime = 20.5;
    longer.paused = false; // still running
    shorter.currentTime = 19;
    await engine.play();
    for (const video of [master, longer, shorter]) {
      expect(video.currentTime).toBe(0);
      expect(video.paused).toBe(false);
    }
    expect(longer.pause).toHaveBeenCalledOnce();
  });
});

describe("playback log", () => {
  it("shows a stuck camera, its restart, and the correction it causes", async () => {
    clearPlaybackLog();
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = engineFor(master, [slave]);
    await engine.play();
    slave.currentTime = 2;
    expect([...engine.drifts()]).toEqual([["Slave 1", 2]]);

    await vi.advanceTimersByTimeAsync(3000);
    const log = formatPlaybackLog();
    expect(log).toContain("Moved Slave 1 from 2.00 to 0.00 to match First camera");
    expect(log).toMatch(/First camera stuck at 0\.00 for \d+ ms, restarting it/);
    expect(log).toMatch(/First camera restart finished after \d+ ms/);
  });
});
