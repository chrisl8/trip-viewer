import type { AviOriginal } from "../ipc/library";
import type { Segment } from "../types/model";

export function sumAvis(avis: AviOriginal[]) {
  return {
    count: avis.length,
    bytes: avis.reduce((n, a) => n + a.sizeBytes, 0),
  };
}

/** The AVI files that go when these segments are deleted. */
export function avisOf(segments: Segment[], avis: AviOriginal[]): AviOriginal[] {
  if (avis.length === 0) return [];
  const names = new Set(
    segments.flatMap((s) => s.channels.map((c) => c.filePath.split(/[\\/]/).pop())),
  );
  return avis.filter((a) => a.video !== null && names.has(a.video));
}
