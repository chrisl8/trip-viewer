import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

function fakeVideo(src: string | null) {
  const calls: string[] = [];
  const events = new EventTarget();
  const video = {
    src,
    loop: false,
    duration: 60,
    time: 0,
    get currentTime() {
      return video.time;
    },
    /** As with src, WebKit looks at it when the jump starts. */
    set currentTime(time: number) {
      video.time = time;
      video.loopedAtSeek = video.loop;
    },
    loopedAtSeek: null as boolean | null,
    /** Whether it looped when it got its src, which is what WebKit looks at. */
    loopedAtLoad: null as boolean | null,
    addEventListener: events.addEventListener.bind(events),
    removeEventListener: events.removeEventListener.bind(events),
    arrived: () => events.dispatchEvent(new Event("seeked")),
    loaded: () => events.dispatchEvent(new Event("loadeddata")),
    pause: () => calls.push("pause"),
    load: () => calls.push(`load:${video.src}`),
    hasAttribute: () => video.src !== null,
    setAttribute: (_: string, v: string) => {
      video.src = v;
      video.loopedAtLoad = video.loop;
    },
    removeAttribute: () => {
      video.src = null;
    },
  };
  return { video, calls, el: video as unknown as HTMLVideoElement };
}

/** The platform is checked once, when the module is loaded. */
async function on(userAgent: string) {
  vi.resetModules();
  vi.stubGlobal("navigator", { userAgent });
  return import("./videoLifecycle");
}

afterEach(() => vi.unstubAllGlobals());

describe("loading a video", () => {
  it("loops while it loads on Linux, and can end after that", async () => {
    const { loadVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo(null);
    for (const src of ["a.mp4", "b.mp4"]) {
      loadVideo(el, src);
      expect(video.src).toBe(src);
      expect(video.loopedAtLoad).toBe(true);
      video.loaded();
      expect(video.loop).toBe(false);
    }
  });

  it("can end after another clip replaced one that was still loading", async () => {
    const { loadVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo(null);
    loadVideo(el, "a.mp4");
    loadVideo(el, "b.mp4");
    expect(video.loopedAtLoad).toBe(true);
    video.loaded();
    expect(video.loop).toBe(false);
  });

  it("does the same when it restores a video", async () => {
    const { restoreVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo(null);
    restoreVideo(el, "a.mp4");
    expect(video.loopedAtLoad).toBe(true);
  });

  it.each(["Macintosh; Intel Mac OS X", "Windows NT 10.0"])("never loops on %s", async (agent) => {
    const { loadVideo } = await on(agent);
    const { el, video } = fakeVideo(null);
    loadVideo(el, "a.mp4");
    expect(video.src).toBe("a.mp4");
    expect(video.loopedAtLoad).toBe(false);
  });
});

describe("moving a video", () => {
  it("loops until it has arrived on Linux", async () => {
    const { seekVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo("a.mp4");
    seekVideo(el, 20);
    expect(video.time).toBe(20);
    expect(video.loopedAtSeek).toBe(true);
    video.arrived();
    expect(video.loop).toBe(false);
  });

  it("stops looping after a second if it never arrives", async () => {
    vi.useFakeTimers();
    const { seekVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo("a.mp4");
    seekVideo(el, 20);
    vi.advanceTimersByTime(1000);
    expect(video.loop).toBe(false);
    vi.useRealTimers();
  });

  it("doesn't loop one that has played to its end, because WebKitGTK couldn't move it", async () => {
    const { seekVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo("a.mp4");
    video.time = 59.5;
    seekVideo(el, 20);
    expect(video.time).toBe(20);
    expect(video.loopedAtSeek).toBe(false);
  });

  it("doesn't loop one that goes to its end, or it would start over", async () => {
    const { seekVideo } = await on("X11; Linux x86_64");
    const { el, video } = fakeVideo("a.mp4");
    for (const time of [59.8, 60]) {
      seekVideo(el, time);
      expect(video.loopedAtSeek).toBe(false);
    }
  });

  it.each(["Macintosh; Intel Mac OS X", "Windows NT 10.0"])("never loops on %s", async (agent) => {
    const { seekVideo } = await on(agent);
    const { el, video } = fakeVideo("a.mp4");
    seekVideo(el, 20);
    expect(video.time).toBe(20);
    expect(video.loopedAtSeek).toBe(false);
  });
});

describe("video lifecycle", () => {
  let releaseVideo: (video: HTMLVideoElement) => void;
  let restoreVideo: (video: HTMLVideoElement, src: string) => void;
  beforeEach(async () => {
    ({ releaseVideo, restoreVideo } = await on("X11; Linux x86_64"));
  });

  it("drops src before load() so the pipeline is torn down, not restarted", () => {
    const { el, calls } = fakeVideo("a.mp4");
    releaseVideo(el);
    expect(calls).toEqual(["pause", "load:null"]);
  });

  it("restores src after a StrictMode release", () => {
    const { el, video } = fakeVideo("a.mp4");
    releaseVideo(el);
    restoreVideo(el, "a.mp4");
    expect(video.src).toBe("a.mp4");
  });

  it("leaves an element that still has a src alone", () => {
    const { el, video } = fakeVideo("a.mp4");
    restoreVideo(el, "b.mp4");
    expect(video.src).toBe("a.mp4");
  });
});
