const IS_LINUX =
  typeof navigator !== "undefined" &&
  navigator.userAgent.includes("Linux") &&
  !navigator.userAgent.includes("Android");

const NEAR_END_S = 1;
const MAX_LOOP_MS = 1000;

/** Videos that were last seen near their end, and not moved since. */
const nearEnd = new WeakSet<HTMLVideoElement>();

/**
 * Release a `<video>` element's media pipeline immediately.
 *
 * Removing the element from the DOM is not enough on WebKitGTK: the
 * GStreamer pipeline, including its NVDEC decoder (~250 MB of VRAM for
 * a 4K HEVC channel), lives until the element is garbage-collected, and
 * the JS heap is too small to trigger that in any useful timeframe.
 * Dropping `src` and calling `load()` tears the pipeline down now.
 */
export function releaseVideo(video: HTMLVideoElement): void {
  video.pause();
  video.removeAttribute("src");
  video.load();
}

/**
 * Undo `releaseVideo` on an element that is still in use. React
 * StrictMode runs effect cleanups once on elements that stay mounted,
 * and React won't re-apply a `src` prop it believes is unchanged.
 */
export function restoreVideo(video: HTMLVideoElement, src: string): void {
  if (!video.hasAttribute("src")) loadVideo(video, src);
}

/**
 * Load another file. Always use this instead of setting `src`.
 *
 * WebKitGTK normally copies the whole file to /var/tmp while it plays, as
 * fast as it can. After a jump it skips ahead, and once it has reached the
 * end it goes back for the part it skipped. From then on, GStreamer's
 * downloadbuffer says it has too little data, although everything that will
 * be played is there. WebKit believes it and stops the camera for 0.2-0.4 s.
 *
 * It doesn't make that copy of a video that loops, and only reads a few
 * seconds ahead (`updateDownloadBufferingFlag` in WebKit's
 * MediaPlayerPrivateGStreamer.cpp). It decides while loading, so the video
 * loops only until then. Otherwise it would never end.
 */
export function loadVideo(video: HTMLVideoElement, src: string): void {
  nearEnd.delete(video);
  if (IS_LINUX) {
    video.loop = true;
    video.addEventListener("loadeddata", () => (video.loop = false), { once: true });
  }
  video.setAttribute("src", src);
}

/**
 * Move a video. Always use this instead of setting `currentTime`.
 *
 * Without the copy (see `loadVideo`), WebKitGTK stops a video at every jump
 * until its buffer is full, and can take seconds to notice that it plays
 * again. If the video has reached its end by then, WebKitGTK mistakes that for
 * a new play() and starts it over at 0:00. It doesn't stop a video that loops
 * (`doSeek` in the same file), so this one loops until it has arrived.
 *
 * That must not be done near the end: a video that arrives there would start
 * over, and WebKitGTK never moves one that has played to its end while it
 * loops. Such a video doesn't always have `ended` set, so its position counts,
 * and it never loops for long.
 */
export function seekVideo(video: HTMLVideoElement, time: number): void {
  nearEnd.delete(video);
  const last = video.duration - NEAR_END_S;
  if (IS_LINUX && video.currentTime < last && time < last) {
    video.loop = true;
    const stopLooping = () => {
      video.loop = false;
      clearTimeout(timer);
      video.removeEventListener("seeked", stopLooping);
    };
    const timer = setTimeout(stopLooping, MAX_LOOP_MS);
    video.addEventListener("seeked", stopLooping);
  }
  video.currentTime = time;
}

/**
 * Calls `onRestart` when a video that played to its end starts over at 0:00
 * although nobody asked for that. WebKitGTK does this now and then, mostly
 * after a jump to the last seconds (see `seekVideo`). Returns a function that
 * stops watching.
 */
export function watchForRestart(video: HTMLVideoElement, onRestart: () => void): () => void {
  const onTime = () => {
    if (video.seeking) return;
    // It comes about four times a second, so the last one can be a bit earlier.
    const margin = NEAR_END_S * Math.max(1, video.playbackRate);
    if (video.currentTime > video.duration - margin) nearEnd.add(video);
    else nearEnd.delete(video);
  };
  const onSeeking = () => {
    if (!nearEnd.has(video) || video.currentTime > video.duration / 2) return;
    nearEnd.delete(video);
    onRestart();
  };
  video.addEventListener("timeupdate", onTime);
  video.addEventListener("seeking", onSeeking);
  return () => {
    video.removeEventListener("timeupdate", onTime);
    video.removeEventListener("seeking", onSeeking);
  };
}
