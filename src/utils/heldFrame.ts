/** The size to draw a held picture at: what the panel shows, but never larger
 *  than the video, so a small panel doesn't copy a whole 4K frame. */
export function heldFrameSize(
  video: { width: number; height: number },
  shown: { width: number; height: number },
  pixelRatio: number,
): { width: number; height: number } {
  const fit = Math.min(shown.width / video.width, shown.height / video.height);
  const scale = Math.min(1, fit * pixelRatio);
  return {
    width: Math.max(1, Math.round(video.width * scale)),
    height: Math.max(1, Math.round(video.height * scale)),
  };
}

/** Copy the picture a `<video>` is showing onto `canvas`. False if it has
 *  none, or if the browser can't copy it. */
export function holdFrame(
  video: HTMLVideoElement,
  canvas: HTMLCanvasElement,
): boolean {
  if (video.error || video.readyState < 2) return false;
  if (!video.videoWidth || !video.clientWidth || !video.clientHeight) return false;
  const size = heldFrameSize(
    { width: video.videoWidth, height: video.videoHeight },
    { width: video.clientWidth, height: video.clientHeight },
    window.devicePixelRatio || 1,
  );
  canvas.width = size.width;
  canvas.height = size.height;
  const context = canvas.getContext("2d");
  if (!context) return false;
  try {
    context.drawImage(video, 0, 0, size.width, size.height);
    return true;
  } catch {
    return false;
  }
}
