import { seekVideo } from "../utils/videoLifecycle";
/** Prime each channel as soon as the new clip has metadata. Wait for its
 * requested frame before revealing it or starting the sync engine. A clip
 * that failed to load counts as done, so it can't hold up the others. */
export function positionOriginalMedia(
  video: HTMLVideoElement,
  target: number,
  positions: Map<HTMLVideoElement, number>,
): boolean {
  if (video.error) return true;
  if (video.readyState < 1 || video.currentSrc !== video.src) return false;
  const duration = Number.isFinite(video.duration) ? video.duration : Infinity;
  const time = Math.min(Math.max(0, target), duration);
  if (positions.get(video) !== time) {
    positions.set(video, time);
    if (Math.abs(video.currentTime - time) > 0.000001) {
      seekVideo(video, time);
      return false;
    }
  }
  return video.readyState >= 2 && !video.seeking;
}
