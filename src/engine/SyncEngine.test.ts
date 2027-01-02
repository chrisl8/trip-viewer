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
    await vi.advanceTimersByTimeAsync(14000);
    expect(useStore.getState().error).toBeNull();
    await vi.advanceTimersByTimeAsync(1000);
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

describe("SyncEngine jumping while it plays", () => {
  // Like a browser: a seek takes until finishSeek(), and ends at its target.
  class SeekingVideo extends FakeVideo {
    seeks: number[] = [];
    constructor() {
      super();
      let time = 0;
      Object.defineProperty(this, "currentTime", {
        get: () => time,
        set: (t: number) => {
          time = t;
          this.seeking = true;
          this.seeks.push(t);
        },
      });
    }
    finishSeek() {
      this.seeking = false;
      this.dispatchEvent(new Event("seeked"));
    }
  }

  async function playing(slaveCount = 2) {
    const master = new SeekingVideo();
    const slaves = Array.from({ length: slaveCount }, () => new SeekingVideo());
    const engine = engineFor(master, slaves);
    await engine.play();
    return { master, slaves, engine };
  }

  describe("with less than half a second left", () => {
    /** Jumps to 0.3 s before the end of 300 s, where Front may restart at 0:00. */
    async function jumpToEnd(onEnded: () => void) {
      const { master, slaves, engine } = await playing();
      for (const camera of [master, ...slaves]) camera.play.mockClear();
      master.addEventListener("ended", onEnded);
      engine.seek(299.7);
      for (const camera of [master, ...slaves]) camera.finishSeek();
      await vi.advanceTimersByTimeAsync(0);
      for (const camera of [master, ...slaves]) expect(camera.play).not.toHaveBeenCalled();
      expect(onEnded).toHaveBeenCalledOnce();
      return { master };
    }

    it("stops at the end if nothing follows", async () => {
      const { master } = await jumpToEnd(vi.fn(() => useStore.getState().setIsPlaying(false)));
      expect(master.seeks).toEqual([299.7, 300]);
      expect(useStore.getState().isPlaying).toBe(false);
    });

    it("still plays a clip that is that short", async () => {
      const master = new SeekingVideo();
      master.duration = 0.4;
      await engineFor(master, []).play();
      expect(master.play).toHaveBeenCalledOnce();
    });

    it("goes on if another clip follows", async () => {
      const { master } = await jumpToEnd(vi.fn());
      expect(master.seeks).toEqual([299.7]);
      expect(useStore.getState().isPlaying).toBe(true);
    });
  });

  it.each([0, 1, 2])("starts no camera before camera %i has arrived", async (last) => {
    const { master, slaves, engine } = await playing();
    const cameras = [master, ...slaves];
    for (const camera of cameras) camera.play.mockClear();
    engine.seek(90);
    expect(useStore.getState().isPlaying).toBe(true);
    cameras.forEach((camera, i) => i !== last && camera.finishSeek());
    await vi.advanceTimersByTimeAsync(3000);
    for (const camera of cameras) expect(camera.paused).toBe(true);

    cameras[last].finishSeek();
    await vi.advanceTimersByTimeAsync(0);
    for (const camera of cameras) {
      expect(camera.paused).toBe(false);
      expect(camera.play).toHaveBeenCalledOnce();
      expect(camera.seeks).toEqual([90]);
    }
  });

  it("waits for the last of several jumps", async () => {
    const { master, slaves, engine } = await playing(1);
    engine.seek(90);
    engine.seek(120);
    await vi.advanceTimersByTimeAsync(0);
    expect(slaves[0].paused).toBe(true);
    master.finishSeek();
    slaves[0].finishSeek();
    await vi.advanceTimersByTimeAsync(0);
    expect(slaves[0].paused).toBe(false);
    expect(slaves[0].currentTime).toBe(120);
  });

  it("leaves them stopped if the user pauses during the jump", async () => {
    const { master, slaves, engine } = await playing();
    engine.seek(90);
    engine.pause();
    master.finishSeek();
    await vi.advanceTimersByTimeAsync(3000);
    for (const video of [master, ...slaves]) expect(video.paused).toBe(true);
  });

  it("doesn't start them when jumping while paused", async () => {
    const { master, slaves, engine } = await playing();
    engine.pause();
    engine.seek(90);
    master.finishSeek();
    for (const slave of slaves) expect(slave.paused).toBe(true);
  });

  it("doesn't touch them after it was disposed", async () => {
    const { master, slaves, engine } = await playing();
    engine.seek(90);
    engine.dispose();
    master.finishSeek();
    for (const slave of slaves) expect(slave.paused).toBe(true);
  });

  // Front stopped for data and the others played on. Moving a camera that plays
  // can take it 10 s or more; pausing it is nothing.
  it("holds a camera that got ahead instead of moving it back", async () => {
    const { master, slaves } = await playing(1);
    master.currentTime = 90;
    master.finishSeek();
    slaves[0].currentTime = 91;
    slaves[0].finishSeek();
    slaves[0].seeks = [];
    await vi.advanceTimersByTimeAsync(1000);
    expect(slaves[0].paused).toBe(true);

    master.currentTime = 90.5;
    master.finishSeek();
    await vi.advanceTimersByTimeAsync(300);
    expect(slaves[0].paused).toBe(true);
    master.currentTime = 91;
    master.seeking = false;
    await vi.advanceTimersByTimeAsync(300);
    expect(slaves[0].paused).toBe(false);
    expect(slaves[0].seeks).toEqual([]);
  });

  async function rearBehind() {
    const cameras = await playing(2);
    const { master, slaves } = cameras;
    master.currentTime = slaves[0].currentTime = 10;
    slaves[1].currentTime = 9;
    for (const video of [master, ...slaves]) {
      video.finishSeek();
      video.seeks = [];
    }
    await vi.advanceTimersByTimeAsync(1000);
    return cameras;
  }

  it("waits for a camera that fell behind instead of moving it", async () => {
    const { master, slaves } = await rearBehind();
    expect(master.paused).toBe(true);
    expect(slaves[0].paused).toBe(true);
    expect(slaves[1].paused).toBe(false);
    expect(useStore.getState().isPlaying).toBe(true);

    slaves[1].currentTime = 10;
    slaves[1].finishSeek();
    slaves[1].seeks = [];
    await vi.advanceTimersByTimeAsync(300);
    for (const video of [master, ...slaves]) {
      expect(video.paused).toBe(false);
      expect(video.seeks).toEqual([]);
    }
  });

  it("waits for two late cameras at the same time", async () => {
    const { master, slaves } = await playing(2);
    master.currentTime = 10;
    for (const slave of slaves) slave.currentTime = 9;
    for (const video of [master, ...slaves]) video.finishSeek();
    await vi.advanceTimersByTimeAsync(1000);
    expect([master, ...slaves].map((v) => v.paused)).toEqual([true, false, false]);
    slaves[0].currentTime = 10;
    slaves[0].finishSeek();
    await vi.advanceTimersByTimeAsync(200);
    expect([master, ...slaves].map((v) => v.paused)).toEqual([true, true, false]);
    slaves[1].currentTime = 10;
    slaves[1].finishSeek();
    await vi.advanceTimersByTimeAsync(300);
    expect([master, ...slaves].map((v) => v.paused)).toEqual([false, false, false]);
  });

  it("moves it after all if it doesn't catch up", async () => {
    const { master, slaves } = await rearBehind();
    await vi.advanceTimersByTimeAsync(6000);
    expect(master.paused).toBe(false);
    expect(slaves[0].paused).toBe(false);
    expect(slaves[1].seeks[0]).toBe(10);
  });

  it("stays stopped if the user pauses while it waits", async () => {
    const { master, slaves, engine } = await rearBehind();
    engine.pause();
    await vi.advanceTimersByTimeAsync(7000);
    for (const video of [master, ...slaves]) expect(video.paused).toBe(true);
  });

  it("plays on from a jump made while it waits", async () => {
    const { master, slaves, engine } = await rearBehind();
    engine.seek(60);
    for (const video of [master, ...slaves]) video.finishSeek();
    await vi.advanceTimersByTimeAsync(200);
    for (const video of [master, ...slaves]) {
      expect(video.paused).toBe(false);
      expect(video.currentTime).toBe(60);
    }
  });

  it("moves a camera back if it is too far ahead to wait", async () => {
    const { slaves } = await playing(1);
    slaves[0].currentTime = 30;
    slaves[0].finishSeek();
    await vi.advanceTimersByTimeAsync(3000);
    expect(slaves[0].currentTime).toBe(0);
    expect(slaves[0].paused).toBe(false);
  });

  it("leaves a camera without footage there stopped", async () => {
    const master = new SeekingVideo();
    const rear = new SeekingVideo();
    const engine = new SyncEngine(
      master.asMedia(),
      [rear.asMedia()],
      ["Rear"],
      [{ concatStart: 0, concatEnd: 100, rate: 10 }],
      [[{ concatStart: 0, concatEnd: 50, rate: 10 }]],
    );
    engines.push(engine);
    await engine.play();
    expect(rear.paused).toBe(false);
    engine.seek(8);
    rear.finishSeek();
    master.finishSeek();
    await vi.advanceTimersByTimeAsync(0);
    expect(master.paused).toBe(false);
    expect(rear.paused).toBe(true);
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
    await vi.advanceTimersByTimeAsync(0);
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

describe("SyncEngine when a restart of the master never finishes", () => {
  beforeEach(() => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  /** Plays until the watchdog has restarted the stuck master. */
  async function restartThatHangs() {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = engineFor(master, [slave]);
    await engine.play();
    const pending = deferredPlay(master);
    master.play.mockClear();
    while (master.play.mock.calls.length === 0) await vi.advanceTimersByTimeAsync(100);
    return { master, slave, engine, pending };
  }

  it("restarts it again if it is still stuck", async () => {
    const { master } = await restartThatHangs();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(master.play.mock.calls.length).toBeGreaterThan(1);
  });

  it("gives a slow restart time to finish", async () => {
    const { master } = await restartThatHangs();
    await vi.advanceTimersByTimeAsync(4000);
    expect(master.play).toHaveBeenCalledOnce();
  });

  it("matches the other cameras again if it plays after all", async () => {
    const { master, slave } = await restartThatHangs();
    slave.currentTime = 30;
    for (let i = 0; i < 80; i++) {
      master.currentTime += 0.1;
      await vi.advanceTimersByTimeAsync(100);
    }
    expect(slave.currentTime).toBeLessThan(10);
  });

  it("stays stopped if the user pauses meanwhile", async () => {
    const { master, slave, engine, pending } = await restartThatHangs();
    engine.pause();
    master.play.mockClear();
    await vi.advanceTimersByTimeAsync(10_000);
    pending.resolve();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(master.play).not.toHaveBeenCalled();
    expect(master.paused && slave.paused).toBe(true);
  });
});

describe("SyncEngine when WebKitGTK starts a camera over at its end", () => {
  async function playing() {
    const front = new FakeVideo();
    const rear = new FakeVideo();
    const ended = vi.fn(() => useStore.getState().setIsPlaying(false));
    front.addEventListener("ended", ended);
    const engine = engineFor(front, [rear]);
    await engine.play();
    return { front, rear, ended, engine };
  }

  function moveTo(video: FakeVideo, time: number, event: string) {
    video.currentTime = time;
    video.dispatchEvent(new Event(event));
  }

  it("ends the clip if it is the master, and plays from the start after that", async () => {
    const { front, rear, ended, engine } = await playing();
    moveTo(front, 299.9, "timeupdate");
    moveTo(front, 0, "seeking");
    expect(ended).toHaveBeenCalledOnce();
    expect(front.paused && rear.paused).toBe(true);
    expect(front.currentTime).toBe(300);

    front.ended = true;
    await engine.play();
    front.ended = false;
    moveTo(front, 0, "seeking");
    expect(ended).toHaveBeenCalledOnce();
    expect(front.paused).toBe(false);
  });

  it("leaves the video alone if the next clip follows", async () => {
    const { front, ended } = await playing();
    ended.mockImplementation(() => {});
    moveTo(front, 299.9, "timeupdate");
    moveTo(front, 0, "seeking");
    await vi.advanceTimersByTimeAsync(0);
    expect(ended).toHaveBeenCalledOnce();
    expect(front.paused).toBe(true);
    expect(front.currentTime).toBe(0);
  });

  it("keeps another camera on its last picture", async () => {
    const { front, rear, ended } = await playing();
    moveTo(front, 299.5, "timeupdate");
    moveTo(rear, 299.9, "timeupdate");
    moveTo(rear, 0.1, "seeking");
    expect(rear.paused).toBe(true);
    expect(rear.currentTime).toBe(300);
    expect(front.paused).toBe(false);
    expect(ended).not.toHaveBeenCalled();
  });

  it("doesn't mistake the user's own jump for it", async () => {
    const { front, ended, engine } = await playing();
    moveTo(front, 299.9, "timeupdate");
    engine.seek(0);
    front.dispatchEvent(new Event("seeking"));
    await vi.advanceTimersByTimeAsync(0);
    expect(ended).not.toHaveBeenCalled();
    expect(front.paused).toBe(false);
  });
});

describe("SyncEngine when a start doesn't finish", () => {
  beforeEach(() => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  /** As in a browser, pause() ends a play() that is still waiting. */
  function start() {
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = engineFor(master, [slave]);
    const pending = deferredPlay(master);
    const pause = master.pause;
    master.pause = vi.fn(() => {
      pause();
      pending.reject(new DOMException("aborted", "AbortError"));
      master.pendingPlay = null;
    });
    void engine.play();
    return { master, slave, engine, pending };
  }

  async function advance(ms: number, moving: FakeVideo[]) {
    for (let passed = 0; passed < ms; passed += 100) {
      for (const video of moving) if (!video.paused) video.currentTime += 0.1;
      await vi.advanceTimersByTimeAsync(100);
    }
  }

  it("restarts another camera that is stuck", async () => {
    const { master, slave } = start();
    await advance(4000, [master]);
    expect(slave.play.mock.calls.length).toBeGreaterThan(1);
    expect(useStore.getState().isPlaying).toBe(true);
  });

  it("restarts the master if it played and then got stuck", async () => {
    const { master, slave } = start();
    await advance(1000, [master, slave]);
    await advance(4000, []);
    expect(master.play.mock.calls.length).toBeGreaterThan(1);
    expect(useStore.getState().isPlaying).toBe(true);
    expect(useStore.getState().error).toBeNull();
    expect(master.paused || slave.paused).toBe(false);
  });

  it("waits for a camera that is behind, and plays on", async () => {
    const { master, slave } = start();
    await advance(1000, [master, slave]);
    master.currentTime += 1;
    await advance(1000, [master, slave]);
    expect(master.pause).toHaveBeenCalled();
    await advance(7000, [master, slave]);
    expect(Math.abs(slave.currentTime - master.currentTime)).toBeLessThan(0.3);
    expect(useStore.getState().isPlaying).toBe(true);
    expect(master.paused || slave.paused).toBe(false);
  });

  it("gives a master that hasn't moved yet much longer", async () => {
    const { master } = start();
    await advance(14_000, []);
    expect(master.play).toHaveBeenCalledOnce();
    await advance(5000, []);
    expect(master.play.mock.calls.length).toBeGreaterThan(1);
    expect(useStore.getState().isPlaying).toBe(true);
  });

  it("stays stopped if the user pauses meanwhile", async () => {
    const { master, slave, engine } = start();
    await advance(1000, [master, slave]);
    engine.pause();
    await advance(5000, []);
    expect(useStore.getState().isPlaying).toBe(false);
    expect(master.paused && slave.paused).toBe(true);
  });
});

describe("playback log", () => {
  it("shows a stuck camera, its restart, and the correction it causes", async () => {
    clearPlaybackLog();
    const master = new FakeVideo();
    const slave = new FakeVideo();
    const engine = engineFor(master, [slave]);
    await engine.play();
    slave.currentTime = 8;
    expect([...engine.drifts()]).toEqual([["Slave 1", 8]]);

    await vi.advanceTimersByTimeAsync(3000);
    const log = formatPlaybackLog();
    expect(log).toContain("Moved Slave 1 from 8.00 to 0.00 to match First camera");
    expect(log).toMatch(/First camera stuck at 0\.00 for \d+ ms, restarting it/);
    expect(log).toMatch(/First camera restart finished after \d+ ms/);
  });
});
