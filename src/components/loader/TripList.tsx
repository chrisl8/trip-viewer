import { useEffect, useMemo, useRef, useState } from "react";
import clsx from "clsx";
import { useStore } from "../../state/store";
import type { Trip } from "../../types/model";
import type { TimelapseJobRow } from "../../ipc/timelapse";
import { getNewestTripsFirst, setNewestTripsFirst } from "../../ipc/tripOrder";
import { TripBadges } from "../sidebar/TripBadges";
import { TripActionsMenu } from "../trip/TripActionsMenu";
import { MergeTripsDialog } from "../trip/MergeTripsDialog";
import { ConfirmDeleteDialog } from "../manage/ConfirmDeleteDialog";
import { formatBytes, formatTripStart } from "../../utils/format";
import { channelsFor } from "../../utils/timelapseChannels";
import { keepVisible } from "../../utils/tripSelection";
import {
  availableRecordingModes,
  countTripsWithoutMode,
  filterTripsByRecordingMode,
  MODE_LABELS,
  type RecordingModeFilter,
} from "../../utils/recordingMode";

function formatDuration(trip: Trip): string {
  const total = trip.segments.reduce((sum, s) => sum + s.durationS, 0);
  const mins = Math.floor(total / 60);
  const secs = Math.round(total % 60);
  return `${mins}m ${secs}s`;
}

/**
 * Sum segment sizes for a trip. Returns `null` when *any* segment has
 * an unknown size — partial totals would mislead, so we'd rather show
 * "—" until the next scan stamps the missing rows.
 */
function tripOriginalsBytes(trip: Trip): number | null {
  if (trip.segments.length === 0) return null;
  let total = 0;
  for (const seg of trip.segments) {
    if (seg.sizeBytes == null) return null;
    total += seg.sizeBytes;
  }
  return total;
}

function tripTimelapseBytes(
  tripId: string,
  jobs: TimelapseJobRow[],
): number | null {
  const tripJobs = jobs.filter(
    (j) => j.tripId === tripId && j.outputSizeBytes != null,
  );
  if (tripJobs.length === 0) return null;
  return tripJobs.reduce((sum, j) => sum + (j.outputSizeBytes ?? 0), 0);
}

/** 3 tiers (8x/16x/60x) for each camera this kind of dashcam can have. */
function possibleTimelapses(trip: Trip): number {
  return 3 * channelsFor([trip]).length;
}

/** Count of distinct (tier, channel) tuples with a `done` render for
 *  this trip, out of `possibleTimelapses`. There's no
 *  sidebar signal for this otherwise — a merge can silently cost you
 *  finished renders with nothing here to warn you first. */
function tripTimelapseCoverage(
  tripId: string,
  jobs: TimelapseJobRow[],
): number {
  const done = new Set<string>();
  for (const j of jobs) {
    if (j.tripId === tripId && j.status === "done") {
      done.add(`${j.tier}/${j.channel}`);
    }
  }
  return done.size;
}

export function TripList() {
  const selectTrip = useStore((s) => s.selectTrip);
  const trips = useStore((s) => s.trips);
  const selectedTripId = useStore((s) => s.selectedTripId);
  const selectedTripIds = useStore((s) => s.selectedTripIds);
  const toggleTripSelection = useStore((s) => s.toggleTripSelection);
  const clearTripSelection = useStore((s) => s.clearTripSelection);
  const undeleted = useStore((s) => s.undeleted);
  // The Manage tab ticks trips in its own table. Showing a second set of
  // checkboxes and delete buttons next to it would only confuse.
  const managing = useStore((s) => s.mainView === "manage");
  const timelapseJobs = useStore((s) => s.timelapseJobs);
  const reclaimableFilter = useStore((s) => s.reclaimableFilter);
  const setReclaimableFilter = useStore((s) => s.setReclaimableFilter);
  const reclaimableIds = useStore(
    (s) => s.librarySummary?.reclaimableTripIds ?? null,
  );
  const libraryFirstLoadDone = useStore((s) => s.libraryFirstLoadDone);
  const archiveRoot = useStore((s) => s.currentArchive?.root);
  // Session-only filter: every library initially shows all of its trips.
  const [modeFilter, setModeFilter] = useState<RecordingModeFilter>("all");
  const [filterArchive, setFilterArchive] = useState(archiveRoot);
  const [newestFirst, setNewestFirst] = useState(false);
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    getNewestTripsFirst()
      .then(setNewestFirst)
      .catch((e) => console.error("Couldn't load the trip order:", e));
  }, []);

  function changeOrder(next: boolean) {
    setNewestFirst(next);
    list.current?.scrollTo({ top: 0 });
    setNewestTripsFirst(next).catch((e) =>
      console.error("Couldn't save the trip order:", e),
    );
  }

  const presentModes = useMemo(() => availableRecordingModes(trips), [trips]);

  // Reset when switching libraries or when deletion removes the selected mode,
  // so the sidebar can't remain filtered by a control that is no longer visible.
  if (
    filterArchive !== archiveRoot ||
    (modeFilter !== "all" && !presentModes.includes(modeFilter))
  ) {
    setFilterArchive(archiveRoot);
    setModeFilter("all");
  }
  const [merging, setMerging] = useState<Trip[] | null>(null);
  const [deleting, setDeleting] = useState<{
    kind: "trips" | "originals";
    trips: Trip[];
  } | null>(null);

  const selectedTrips = trips.filter((t) => selectedTripIds.has(t.id));
  const canMerge = selectedTrips.length >= 2;
  const originalsSelectable = selectedTrips.filter((t) => !t.archiveOnly);

  const activeModeFilter: RecordingModeFilter =
    filterArchive === archiveRoot &&
    (modeFilter === "all" || presentModes.includes(modeFilter))
      ? modeFilter
      : "all";

  const reclaimableTrips = useMemo(() => {
    if (!reclaimableFilter || !reclaimableIds) return trips;
    const allow = new Set(reclaimableIds);
    return trips.filter((t) => allow.has(t.id));
  }, [trips, reclaimableFilter, reclaimableIds]);

  // Apply both filters together; the existing selection effect then removes
  // hidden trips from selection, keeping bulk merge and delete actions safe.
  const visibleTrips = useMemo(() => {
    // The store keeps trips from oldest to newest.
    const shown = filterTripsByRecordingMode(reclaimableTrips, activeModeFilter);
    return newestFirst ? [...shown].reverse() : shown;
  }, [reclaimableTrips, activeModeFilter, newestFirst]);
  const withoutMode = useMemo(
    () =>
      activeModeFilter === "all" ? 0 : countTripsWithoutMode(reclaimableTrips),
    [reclaimableTrips, activeModeFilter],
  );

  // Never leave hidden trips selected: merge and delete act on the whole
  // selection, so the user must be able to see all of it.
  useEffect(() => {
    useStore.setState((s) => {
      const next = keepVisible(
        s.selectedTripIds,
        visibleTrips.map((t) => t.id),
      );
      return next === s.selectedTripIds ? {} : { selectedTripIds: next };
    });
  }, [visibleTrips]);

  function onRowClick(e: React.MouseEvent, tripId: string) {
    // Shift = range from anchor; Ctrl/Cmd = toggle one into the
    // multi-selection. preventDefault stops the browser from text-selecting
    // row labels while range-clicking.
    if (!managing && e.shiftKey) {
      e.preventDefault();
      toggleTripSelection(tripId, {
        range: true,
        order: visibleTrips.map((t) => t.id),
      });
      return;
    }
    if (!managing && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      toggleTripSelection(tripId);
      return;
    }
    // Plain click: open the trip and make it the anchor, so a follow-up
    // Shift-click ranges from here. Ticked trips stay ticked.
    useStore.setState({ tripSelectionAnchorId: tripId });
    selectTrip(tripId);
  }

  if (!libraryFirstLoadDone) {
    return (
      <div className="flex items-center gap-2 px-3 py-4 text-sm text-neutral-500">
        <span
          className="inline-block h-3 w-3 animate-pulse rounded-full bg-blue-500"
          aria-hidden
        />
        Loading library…
      </div>
    );
  }

  if (trips.length === 0) {
    return (
      <p className="px-3 py-4 text-sm text-neutral-500">
        No trips loaded. Open a folder to begin.
      </p>
    );
  }

  return (
    <>
      {/* A filter is useful only when the library has more than one recording mode. */}
      {presentModes.length > 1 && (
        <div
          role="group"
          aria-label="Filter trips by recording mode"
          className="flex flex-wrap gap-1 border-b border-neutral-800 px-2 py-2"
        >
          {(["all", ...presentModes] as RecordingModeFilter[]).map((mode) => (
            <button
              key={mode}
              type="button"
              aria-pressed={activeModeFilter === mode}
              onClick={() => setModeFilter(mode)}
              title={
                mode === "all"
                  ? "Show all trips"
                  : `Show trips containing ${MODE_LABELS[mode].toLowerCase()} recordings`
              }
              className={clsx(
                "rounded px-2 py-0.5 text-xs font-medium",
                activeModeFilter === mode
                  ? "bg-blue-600 text-white"
                  : "bg-neutral-800 text-neutral-300 hover:bg-neutral-700",
              )}
            >
              {MODE_LABELS[mode]}
            </button>
          ))}
        </div>
      )}
      {/* Explain an empty result without changing the existing library-empty message. */}
      {activeModeFilter !== "all" && visibleTrips.length === 0 && (
        <p className="px-3 py-4 text-sm text-neutral-500">
          No matching {MODE_LABELS[activeModeFilter].toLowerCase()} recordings.
        </p>
      )}
      {withoutMode > 0 && (
        <p className="mx-2 mt-2 px-2 py-1.5 text-xs text-neutral-400">
          {withoutMode === 1
            ? "1 trip with only timelapses isn't shown. Its original clips were deleted, so it can't be filtered by recording mode."
            : `${withoutMode} trips with only timelapses aren't shown. Their original clips were deleted, so they can't be filtered by recording mode.`}{" "}
          Choose All to see {withoutMode === 1 ? "it" : "them"}.
        </p>
      )}
      {reclaimableFilter && (
        <div className="mx-2 mt-2 flex items-center gap-2 rounded-md border border-emerald-800 bg-emerald-950/60 px-2 py-1.5 text-xs text-emerald-200">
          <span className="flex-1">
            Showing {visibleTrips.length}{" "}
            {visibleTrips.length === 1 ? "trip" : "trips"} with reclaimable
            originals
          </span>
          <button
            onClick={() => setReclaimableFilter(false)}
            className="rounded px-2 py-0.5 text-emerald-300 hover:bg-emerald-900 hover:text-emerald-100"
            title="Show all trips again"
          >
            Clear
          </button>
        </div>
      )}
      {!managing && selectedTrips.length === 0 && visibleTrips.length > 0 && (
        <p
          className="mx-2 mt-2 px-2 py-1.5 text-xs text-neutral-500"
          title="Ctrl-click (Cmd on Mac) adds or removes one trip."
        >
          Tick trips to merge or delete · Shift-click for a range
        </p>
      )}
      {!managing && selectedTrips.length > 0 && (
        <div className="mx-2 mt-2 rounded-md border border-sky-700 bg-sky-950/60 px-2 py-1.5 text-xs text-sky-200">
          <div className="flex items-center gap-2">
            <span className="flex-1">
              {selectedTrips.length}{" "}
              {selectedTrips.length === 1 ? "trip" : "trips"} selected
            </span>
            <button
              onClick={() => clearTripSelection()}
              className="rounded px-2 py-0.5 text-sky-300 hover:bg-sky-900 hover:text-sky-100"
              title="Clear the selection"
            >
              Clear
            </button>
          </div>
          <div className="mt-1.5 flex flex-wrap gap-1.5">
            <button
              onClick={() => setMerging(selectedTrips)}
              disabled={!canMerge}
              className={clsx(
                "rounded px-2 py-0.5 font-medium",
                canMerge
                  ? "bg-sky-700 text-white hover:bg-sky-600"
                  : "cursor-not-allowed bg-neutral-800 text-neutral-500",
              )}
              title={
                canMerge
                  ? "Merge the selected trips into one"
                  : "Select at least one more trip to enable merge"
              }
            >
              Merge…
            </button>
            <button
              onClick={() =>
                setDeleting({ kind: "originals", trips: originalsSelectable })
              }
              disabled={originalsSelectable.length === 0}
              className={clsx(
                "rounded px-2 py-0.5 font-medium",
                originalsSelectable.length > 0
                  ? "bg-amber-800 text-amber-100 hover:bg-amber-700"
                  : "cursor-not-allowed bg-neutral-800 text-neutral-500",
              )}
              title={
                originalsSelectable.length > 0
                  ? "Trash the source files, keep the timelapse archives"
                  : "No selected trip still has originals to delete"
              }
            >
              Delete originals…
            </button>
            <button
              onClick={() =>
                setDeleting({ kind: "trips", trips: selectedTrips })
              }
              className="rounded bg-red-800 px-2 py-0.5 font-medium text-red-100 hover:bg-red-700"
              title="Trash originals and timelapse archives, remove the trips"
            >
              Delete trips…
            </button>
          </div>
        </div>
      )}

      {trips.length > 1 && (
        <select
          aria-label="Order of the trips"
          value={newestFirst ? "newest" : "oldest"}
          onChange={(e) => changeOrder(e.target.value === "newest")}
          className="mx-4 mt-2 self-start rounded border border-neutral-700 bg-neutral-900 px-2 py-1 text-xs text-neutral-300"
        >
          <option value="oldest">Oldest first</option>
          <option value="newest">Newest first</option>
        </select>
      )}

      {/* Extra right padding reserves a gutter for the scroll container's
          scrollbar so the per-row kebab (right-1) sits clear of the
          scrollbar track and can't be clicked through it by accident. */}
      <ul
        ref={list}
        className="flex flex-col gap-1 overflow-y-auto py-2 pl-2 pr-4 [scrollbar-gutter:stable]"
      >
        {visibleTrips.map((trip) => {
          const active = trip.id === selectedTripId;
          const archive = trip.archiveOnly === true;
          const eventCount = trip.segments.filter((s) => s.isEvent).length;
          const selected = selectedTripIds.has(trip.id);
          const archiveBytes = archive
            ? tripTimelapseBytes(trip.id, timelapseJobs)
            : null;
          const originalsBytes = archive ? null : tripOriginalsBytes(trip);
          const timelapseCoverage = archive
            ? null
            : tripTimelapseCoverage(trip.id, timelapseJobs);
          return (
            <li key={trip.id}>
              <div
                className={clsx(
                  "group relative flex items-start rounded-md transition-colors",
                  active
                    ? "bg-neutral-700 text-white"
                    : "text-neutral-300 hover:bg-neutral-800",
                  // Multi-selected trips get a sky-blue ring so the user
                  // can see the group selection at a glance while scrolling.
                  selected && !managing && "ring-1 ring-inset ring-sky-500",
                )}
              >
                <label
                  className={clsx(
                    "flex cursor-pointer select-none self-stretch py-2.5 pl-2 pr-1",
                    managing && "invisible",
                    selectedTrips.length === 0 &&
                      "opacity-40 transition-opacity focus-within:opacity-100 group-hover:opacity-100",
                  )}
                  title="Select this trip (Shift-click for a range)"
                >
                  <input
                    type="checkbox"
                    className="self-start"
                    checked={selected}
                    aria-label={`Select trip ${formatTripStart(trip.startTime)}`}
                    onChange={(e) => {
                      const { shiftKey } = e.nativeEvent as MouseEvent;
                      toggleTripSelection(trip.id, {
                        range: shiftKey,
                        order: visibleTrips.map((t) => t.id),
                      });
                    }}
                  />
                </label>
                <button
                  onClick={(e) => onRowClick(e, trip.id)}
                  className="min-w-0 flex-1 select-none py-2 pl-1 pr-3 text-left text-sm"
                >
                  <div className="flex flex-wrap items-center gap-x-2 pr-7 font-medium">
                    <span className="whitespace-nowrap">{formatTripStart(trip.startTime)}</span>
                    {archive && (
                      <span
                        className="rounded-sm bg-amber-900/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-amber-200"
                        title="Original files have been deleted; only the timelapse archive remains."
                      >
                        Archive
                      </span>
                    )}
                    {timelapseCoverage != null && timelapseCoverage > 0 && (
                      <span
                        className="rounded-sm bg-sky-900/60 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-sky-200"
                        title={`${timelapseCoverage} of ${possibleTimelapses(trip)} possible timelapse renders done. Merging this trip with another may delete finished renders if their coverage doesn't match.`}
                      >
                        Timelapse {timelapseCoverage}/{possibleTimelapses(trip)}
                      </span>
                    )}
                  </div>
                  <div className="text-xs text-neutral-500">
                    {archive
                      ? `Timelapse only · ${formatBytes(archiveBytes)}`
                      : `${trip.segments.length} ${trip.segments.length === 1 ? "segment" : "segments"} · ${formatDuration(trip)} · ${formatBytes(originalsBytes)}`}
                  </div>
                  {eventCount > 0 && (
                    <div className="text-xs text-amber-400">
                      {eventCount} event {eventCount === 1 ? "clip" : "clips"}
                    </div>
                  )}
                  {undeleted[trip.id] && (
                    <div className="text-xs text-red-400" title={undeleted[trip.id]}>
                      Couldn&apos;t delete everything
                    </div>
                  )}
                  <TripBadges tripId={trip.id} archiveOnly={archive} />
                </button>
                <div className="absolute right-1 top-1 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                  <TripActionsMenu trip={trip} />
                </div>
              </div>
            </li>
          );
        })}
      </ul>

      {merging && (
        <MergeTripsDialog
          marked={merging}
          onClose={() => setMerging(null)}
        />
      )}
      {deleting && (
        <ConfirmDeleteDialog
          kind={deleting.kind}
          items={deleting.trips.map((trip) => ({
            trip,
            segments: trip.segments,
          }))}
          onClose={() => setDeleting(null)}
        />
      )}
    </>
  );
}
