/**
 * Ids to select for a Shift-click: everything from the anchor through
 * `clickedId`, inclusive, in visible order. `anchors` are tried in order,
 * and the first one that is visible wins. With no usable anchor, only the
 * clicked id is returned.
 */
export function selectionRange(
  order: string[],
  anchors: (string | null)[],
  clickedId: string,
): string[] {
  const clicked = order.indexOf(clickedId);
  const anchor = anchors
    .map((id) => (id === null ? -1 : order.indexOf(id)))
    .find((i) => i >= 0);
  if (clicked < 0 || anchor === undefined) return [clickedId];
  return order.slice(Math.min(anchor, clicked), Math.max(anchor, clicked) + 1);
}

/** Drops ids that aren't visible. Returns the same set if none were. */
export function keepVisible(
  selected: Set<string>,
  visible: string[],
): Set<string> {
  const allow = new Set(visible);
  const next = new Set([...selected].filter((id) => allow.has(id)));
  return next.size === selected.size ? selected : next;
}
