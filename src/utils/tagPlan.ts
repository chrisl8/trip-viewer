import type { Segment, Tag } from "../types/model";
import type { DeleteItem } from "./deletePlan";

export interface TagPlan {
  /** Trips with something ticked, and how many of their segments are. */
  trips: { item: DeleteItem; count: number }[];
  segmentCount: number;
  /** Segments that will really change; the rest already are as asked. */
  changing: string[];
}

/** What adding or removing a user tag does to the ticked segments. */
export function planTagChange(
  items: DeleteItem[],
  tagsBySegment: Map<string, Tag[]>,
  name: string,
  add: boolean,
): TagPlan {
  const live = (s: Segment) => !s.isTombstone;
  const tagged = (s: Segment) =>
    (tagsBySegment.get(s.id) ?? []).some(
      (t) => t.name === name && t.source === "user",
    );
  const segments = items.flatMap((i) => i.segments.filter(live));
  return {
    trips: items
      .map((item) => ({ item, count: item.segments.filter(live).length }))
      .filter((t) => t.count > 0),
    segmentCount: segments.length,
    changing: segments.filter((s) => tagged(s) !== add).map((s) => s.id),
  };
}
