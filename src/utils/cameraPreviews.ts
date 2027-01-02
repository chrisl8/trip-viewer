import type { CameraPreview } from "../ipc/library";
import type { Segment } from "../types/model";

export function sumPreviews(previews: CameraPreview[]) {
  return {
    count: previews.length,
    bytes: previews.reduce((n, p) => n + p.sizeBytes, 0),
  };
}

/** Previews whose full video is in the library. Any other may be all that is
 *  left of its recording. */
export function removablePreviews(previews: CameraPreview[]): CameraPreview[] {
  return previews.filter((p) => p.video !== null);
}

/** The previews that go when these segments are deleted. */
export function previewsOf(
  segments: Segment[],
  previews: CameraPreview[],
): CameraPreview[] {
  if (previews.length === 0) return [];
  const paths = new Set(
    segments.flatMap((s) => s.channels.map((c) => c.filePath)),
  );
  return previews.filter((p) => p.video !== null && paths.has(p.video));
}
