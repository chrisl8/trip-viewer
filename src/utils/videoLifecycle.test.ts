import { describe, expect, it } from "vitest";
import { releaseVideo, restoreVideo } from "./videoLifecycle";

function fakeVideo(src: string | null) {
  const calls: string[] = [];
  const video = {
    src,
    pause: () => calls.push("pause"),
    load: () => calls.push(`load:${video.src}`),
    hasAttribute: () => video.src !== null,
    setAttribute: (_: string, v: string) => {
      video.src = v;
    },
    removeAttribute: () => {
      video.src = null;
    },
  };
  return { video, calls, el: video as unknown as HTMLVideoElement };
}

describe("video lifecycle", () => {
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
