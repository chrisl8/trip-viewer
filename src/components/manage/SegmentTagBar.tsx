import { useEffect, useState } from "react";
import clsx from "clsx";
import { addUserTag, removeUserTag } from "../../ipc/tags";
import { useStore } from "../../state/store";
import type { Segment, Tag } from "../../types/model";
import type { DeleteItem } from "../../utils/deletePlan";
import { CATEGORY_COLORS } from "../../utils/tagColors";
import { PlaceDialog } from "../places/PlaceDialog";
import { ConfirmDeleteDialog } from "./ConfirmDeleteDialog";
import { TagBadge } from "./TagBadge";

interface Props {
  segment: Segment;
}

/**
 * Stable reference for the "no tags yet" case. Must NOT inline `?? []`
 * in the selector — that returns a fresh array per call and zustand's
 * `Object.is` snapshot check then sees a new value every render,
 * triggering an infinite update loop.
 */
const EMPTY_TAGS: Tag[] = [];

/**
 * Thin strip above the timeline showing the current segment's tags as
 * colored pills, plus a row of outlined toggle pills for every
 * developer-curated user-applicable tag (e.g. `parked`, `keep`). Click
 * a toggle pill to add/remove that tag on the current segment.
 */
export function SegmentTagBar({ segment }: Props) {
  const tags = useStore((s) => s.tagsBySegmentId[segment.id] ?? EMPTY_TAGS);
  const userApplicable = useStore((s) => s.userApplicableTags);
  const refreshTripTags = useStore((s) => s.refreshTripTags);
  const selectedTripId = useStore((s) => s.selectedTripId);
  const refreshTripTagCounts = useStore((s) => s.refreshTripTagCounts);
  const refreshPlaces = useStore((s) => s.refreshPlaces);
  const setActiveSegmentId = useStore((s) => s.setActiveSegmentId);
  const setIsPlaying = useStore((s) => s.setIsPlaying);
  const gpsByFile = useStore((s) => s.gpsByFile);
  const selectionMode = useStore((s) => s.selectionMode);
  const selectedSegmentIds = useStore((s) => s.selectedSegmentIds);
  const enterSelectionMode = useStore((s) => s.enterSelectionMode);
  const exitSelectionMode = useStore((s) => s.exitSelectionMode);
  const [busyName, setBusyName] = useState<string | null>(null);
  const [placeDialogGps, setPlaceDialogGps] = useState<
    { lat: number; lon: number } | "empty" | null
  >(null);
  // What the open delete dialog is about, fixed when it was opened.
  const [deleting, setDeleting] = useState<DeleteItem | null>(null);

  // Esc cancels selection mode (only if no dialog is open, since the
  // dialog has its own Esc handler that should win).
  useEffect(() => {
    if (!selectionMode) return;
    if (deleting) return;
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") exitSelectionMode();
    }
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [selectionMode, deleting, exitSelectionMode]);

  function onSaveAsPlace() {
    const path = segment.channels[0]?.filePath;
    const points = path ? gpsByFile[path] ?? [] : [];
    const locked = points.filter((p) => p.fixOk);
    if (locked.length === 0) {
      // Open the dialog empty so the user can type lat/lon manually.
      setPlaceDialogGps("empty");
      return;
    }
    // Mean of the locked points. For stationary/parked segments every
    // point is at the same spot, so mean == that spot. For moving
    // segments the user shouldn't really be saving a place here.
    let sumLat = 0;
    let sumLon = 0;
    for (const p of locked) {
      sumLat += p.lat;
      sumLon += p.lon;
    }
    setPlaceDialogGps({
      lat: sumLat / locked.length,
      lon: sumLon / locked.length,
    });
  }

  function askToDelete(ids: Set<string>) {
    const trip = useStore
      .getState()
      .trips.find((t) => t.id === selectedTripId);
    const segments = trip?.segments.filter((s) => ids.has(s.id)) ?? [];
    if (trip && segments.length > 0) setDeleting({ trip, segments });
  }

  /** If the clip on screen was deleted, move on to the next one that
   *  wasn't, or the one before when there is none. */
  function afterDelete({ trip, segments }: DeleteItem) {
    exitSelectionMode();
    if (selectedTripId) void refreshTripTags(selectedTripId);
    const current = useStore
      .getState()
      .trips.find((t) => t.id === trip.id)
      ?.segments.find((s) => s.id === segment.id);
    if (current && !current.isTombstone) return;

    const deleted = new Set(segments.map((s) => s.id));
    const from = trip.segments.findIndex((s) => s.id === segment.id);
    const survives = (s: Segment) => !deleted.has(s.id);
    const next =
      trip.segments.slice(from + 1).find(survives) ??
      trip.segments.slice(0, Math.max(from, 0)).reverse().find(survives);
    if (!next) setIsPlaying(false);
    setActiveSegmentId(next?.id ?? null);
  }

  const deleteDialog = deleting && (
    <ConfirmDeleteDialog
      kind="clips"
      items={[deleting]}
      onDeleted={() => afterDelete(deleting)}
      onClose={() => setDeleting(null)}
    />
  );

  async function toggleTag(name: string) {
    const currentlyHas = tags.some((t) => t.name === name);
    setBusyName(name);
    try {
      if (currentlyHas) {
        await removeUserTag([segment.id], name);
      } else {
        await addUserTag([segment.id], name);
      }
      if (selectedTripId) await refreshTripTags(selectedTripId);
      await refreshTripTagCounts();
    } catch (e) {
      console.error(`toggleTag(${name}) failed`, e);
    } finally {
      setBusyName(null);
    }
  }

  if (selectionMode) {
    const selectedCount = selectedSegmentIds.size;
    return (
      <>
        <div className="flex items-center gap-3 border-y border-rose-900/60 bg-rose-950/30 px-4 py-1.5 text-sm">
          <span className="font-medium text-rose-200">Selection mode</span>
          <span className="text-xs text-rose-300/80">
            Click segments on the timeline to add or remove. Shift-click for
            ranges. Esc to exit.
          </span>
          <span className="ml-auto text-rose-200">
            {selectedCount}{" "}
            {selectedCount === 1 ? "segment" : "segments"} selected
          </span>
          <button
            onClick={() => askToDelete(selectedSegmentIds)}
            disabled={selectedCount === 0}
            className={clsx(
              "rounded px-2 py-0.5 text-xs",
              selectedCount === 0
                ? "cursor-not-allowed border border-neutral-700 text-neutral-500"
                : "bg-red-700 text-white hover:bg-red-600",
            )}
          >
            Delete selected…
          </button>
          <button
            onClick={() => exitSelectionMode()}
            className="rounded border border-neutral-700 px-2 py-0.5 text-xs text-neutral-300 hover:bg-neutral-800"
          >
            Cancel
          </button>
        </div>
        {deleteDialog}
      </>
    );
  }

  return (
    <div className="flex items-center gap-2 px-4 py-1">
      {tags.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {tags.map((tag) => (
            <TagBadge
              key={tag.id ?? `${tag.name}-${tag.source}`}
              tag={tag}
              compact
            />
          ))}
        </div>
      )}
      <div className="ml-auto flex flex-wrap items-center gap-1">
        {segment.gpsSupported && (
          <button
            onClick={onSaveAsPlace}
            className="rounded border border-neutral-700 px-2 py-0.5 text-xs text-neutral-400 transition-colors hover:border-rose-500 hover:text-rose-300"
            title="Save this segment's GPS location as a named place"
          >
            Save as place…
          </button>
        )}
        {userApplicable.map((ut) => {
          const active = tags.some((t) => t.name === ut.name);
          const colors = CATEGORY_COLORS[ut.category];
          const busy = busyName === ut.name;
          return (
            <button
              key={ut.name}
              onClick={() => void toggleTag(ut.name)}
              disabled={busy}
              title={ut.description}
              className={clsx(
                "rounded border px-2 py-0.5 text-xs transition-colors",
                active
                  ? clsx(colors.bg, colors.text, colors.border)
                  : clsx(
                      "border-neutral-700 text-neutral-400",
                      colors.hoverBorder,
                      colors.hoverText,
                    ),
                busy && "opacity-50",
              )}
            >
              {active ? "✓ " : ""}
              {ut.displayName}
            </button>
          );
        })}
        <button
          onClick={() => enterSelectionMode()}
          className="rounded border border-neutral-700 px-2 py-0.5 text-xs text-neutral-400 transition-colors hover:border-rose-500 hover:text-rose-300"
          title="Select multiple segments to delete in bulk"
        >
          Select segments…
        </button>
        <button
          onClick={() => askToDelete(new Set([segment.id]))}
          className="rounded border border-neutral-700 px-2 py-0.5 text-xs text-neutral-400 transition-colors hover:border-red-500 hover:text-red-300"
          title="Delete this segment (move all channel files to OS trash)"
        >
          Delete segment…
        </button>
      </div>
      {placeDialogGps !== null && (
        <PlaceDialog
          initialLat={
            placeDialogGps !== "empty" ? placeDialogGps.lat : undefined
          }
          initialLon={
            placeDialogGps !== "empty" ? placeDialogGps.lon : undefined
          }
          onClose={() => setPlaceDialogGps(null)}
          onSaved={() => void refreshPlaces()}
        />
      )}
      {deleteDialog}
    </div>
  );
}
