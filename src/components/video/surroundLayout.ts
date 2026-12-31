import {
  LABEL_FRONT,
  LABEL_LEFT_MIRROR,
  LABEL_REAR,
  LABEL_RIGHT_MIRROR,
} from "../../types/model";

/** Where each camera of a surround-view system goes: front above rear in the
 *  middle, and the mirrors turned beside them, so that forward is up. */
export const SURROUND_CELLS: Record<
  string,
  { column: number; row: string; turn?: -90 | 90 }
> = {
  [LABEL_LEFT_MIRROR]: { column: 1, row: "1 / 3", turn: -90 },
  [LABEL_FRONT]: { column: 2, row: "1 / 2" },
  [LABEL_REAR]: { column: 2, row: "2 / 3" },
  [LABEL_RIGHT_MIRROR]: { column: 3, row: "1 / 3", turn: 90 },
};

/** Exactly the four cameras, or the picture would have a hole in it. */
export function hasSurroundView(labels: string[]): boolean {
  return (
    labels.length === Object.keys(SURROUND_CELLS).length &&
    labels.every((l) => l in SURROUND_CELLS)
  );
}

export const SURROUND_GAP = 4;

/** Pixel sizes that fit the four 16:9 pictures together without black bars
 *  between them, as large as the area allows. */
export function surroundSizes(width: number, height: number) {
  const g = SURROUND_GAP;
  const shape = 9 / 16;
  // Total height = 2 * middle * shape + g, and a mirror is that high and
  // 9/16 as wide. Total width = middle + 2 mirrors + 2 gaps.
  const byHeight = (height - g) / (2 * shape);
  const byWidth = (width - 2 * g - 2 * g * shape) / (1 + 4 * shape * shape);
  const middle = Math.max(0, Math.min(byHeight, byWidth));
  const row = middle * shape;
  const mirrorHeight = 2 * row + g;
  return { middle, row, mirror: mirrorHeight * shape, mirrorHeight };
}
