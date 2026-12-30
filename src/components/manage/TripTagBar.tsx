import { useStore } from "../../state/store";
import { TagBadge } from "./TagBadge";

/** Places passed in clips that are gone, tagged on the trip itself. */
export function TripTagBar({ tripId }: { tripId: string }) {
  const tags = useStore((s) => s.tagsByTripId[tripId]);
  if (!tags?.length) return null;
  return (
    <div className="flex flex-wrap items-center gap-1 px-4 py-1 text-xs text-neutral-500">
      This trip:
      {tags.map((tag) => (
        <TagBadge key={tag.id ?? tag.name} tag={tag} compact />
      ))}
    </div>
  );
}
