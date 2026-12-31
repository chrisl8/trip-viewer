import type { AviOriginal } from "../ipc/library";
import type { Segment } from "../types/model";

export function sumAvis(avis: AviOriginal[]) {
  return {
    count: avis.length,
    bytes: avis.reduce((n, a) => n + a.sizeBytes, 0),
  };
}

/** AVIs whose MP4 has everything, as far as we know without reading them. */
export function removableAvis(avis: AviOriginal[]): AviOriginal[] {
  return avis.filter((a) => a.video !== null && !a.tooShort);
}

/** What to make videos of when some are too short. AVIs without one are
 *  included, because an older version refused some that work now. */
export function avisToRemake(avis: AviOriginal[]): AviOriginal[] {
  if (!avis.some((a) => a.tooShort)) return [];
  return avis.filter((a) => a.tooShort || a.video === null);
}

/** The AVI files that go when these segments are deleted. */
export function avisOf(segments: Segment[], avis: AviOriginal[]): AviOriginal[] {
  if (avis.length === 0) return [];
  const names = new Set(
    segments.flatMap((s) => s.channels.map((c) => c.filePath.split(/[\\/]/).pop())),
  );
  return avis.filter((a) => a.video !== null && names.has(a.video));
}
