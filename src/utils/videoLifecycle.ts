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
  if (!video.hasAttribute("src")) video.setAttribute("src", src);
}
