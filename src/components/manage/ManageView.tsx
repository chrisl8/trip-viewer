import { type MouseEvent, useEffect, useMemo, useRef, useState } from "react";
import clsx from "clsx";
import {
  addUserTag,
  getAllTags,
  removeUserTag,
  type UserApplicableTag,
} from "../../ipc/tags";
import { type TripCoverage, tripTimelapseCoverage } from "../../ipc/timelapse";
import {
  type AviOriginal,
  type CameraPreview,
  listAviOriginals,
  listCameraPreviews,
} from "../../ipc/library";
import { avisToRemake, removableAvis, sumAvis } from "../../utils/aviOriginals";
import { removablePreviews, sumPreviews } from "../../utils/cameraPreviews";
import { describeMissing, isComplete } from "../../utils/timelapseCoverage";
import { useStore } from "../../state/store";
import type { Segment, Tag, Trip } from "../../types/model";
import type { DeleteItem, DeleteKind } from "../../utils/deletePlan";
import { formatBytes, formatTripStart } from "../../utils/format";
import {
  buildManageRows,
  filtersClips,
  isFiltering,
  type ManageFilter,
  type ManageRow,
  type ManageSortKey,
  NO_FILTER,
} from "../../utils/manageRows";
import {
  CATEGORY_COLORS,
  categoryForTag,
  displayNameForTag,
} from "../../utils/tagColors";
import { keepVisible, selectionRange } from "../../utils/tripSelection";
import { plural } from "../../utils/tripSummary";
import { ConfirmDeleteDialog } from "./ConfirmDeleteDialog";
import { ConfirmTagDialog } from "./ConfirmTagDialog";
import { planTagChange, type TagPlan } from "../../utils/tagPlan";
import { RemakeVideosDialog } from "./RemakeVideosDialog";
import { RemoveAvisDialog } from "./RemoveAvisDialog";
import { RemovePreviewsDialog } from "./RemovePreviewsDialog";
import { TagBadge } from "./TagBadge";

const LENGTHS = [1, 2, 5, 10, 30];
const NO_TAGS: Tag[] = [];

function formatLength(seconds: number): string {
  const total = Math.round(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  return h > 0 ? `${h}h ${m}m` : `${m}m ${total % 60}s`;
}

function toggled(set: Set<string>, id: string): Set<string> {
  const next = new Set(set);
  if (!next.delete(id)) next.add(id);
  return next;
}

/**
 * Library clean-up: every trip in one table, each expandable to its clips.
 *
 * Three rules keep deletes predictable. Either trips or clips are ticked,
 * never both. Anything a filter hides is unticked. And a trip can't be
 * ticked while the filter hides some of its clips.
 */
export function ManageView() {
  const selectTrip = useStore((s) => s.selectTrip);
  const trips = useStore((s) => s.trips);
  const jobs = useStore((s) => s.timelapseJobs);
  const scans = useStore((s) => s.scanCoverage);
  const scanRunning = useStore((s) => s.scanRunning);
  const refreshScanCoverage = useStore((s) => s.refreshScanCoverage);
  const refreshTripTagCounts = useStore((s) => s.refreshTripTagCounts);
  const placesById = useStore((s) => s.placesById);
  const userTags = useStore((s) => s.userApplicableTags);
  const undeleted = useStore((s) => s.undeleted);
  const reclaimable = useStore((s) => s.reclaimableFilter);
  const setReclaimable = useStore((s) => s.setReclaimableFilter);
  const reclaimableIds = useStore(
    (s) => s.librarySummary?.reclaimableTripIds ?? null,
  );
  const tripIds = useStore((s) => s.selectedTripIds);
  const { filter, sort, expanded, clipIds } = useStore((s) => s.manage);
  const setManage = useStore((s) => s.setManage);

  const [tags, setTags] = useState<Tag[]>([]);
  const [timelapses, setTimelapses] = useState<Map<string, TripCoverage>>(
    new Map(),
  );
  const [anchorId, setAnchorId] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<{
    kind: DeleteKind;
    items: DeleteItem[];
  } | null>(null);
  const [avis, setAvis] = useState<AviOriginal[]>([]);
  const [removingAvis, setRemovingAvis] = useState(false);
  const [remaking, setRemaking] = useState(false);
  const [previews, setPreviews] = useState<CameraPreview[]>([]);
  const [removingPreviews, setRemovingPreviews] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [tagging, setTagging] = useState<{
    tag: UserApplicableTag;
    add: boolean;
    plan: TagPlan;
  } | null>(null);

  async function refreshTags() {
    setTags(await getAllTags());
  }

  useEffect(() => {
    if (scanRunning) return;
    refreshTags().catch((e) => setError(String(e)));
    void refreshScanCoverage();
  }, [scanRunning, refreshScanCoverage]);

  // Checks the disk, so wait for a burst of changes to settle.
  useEffect(() => {
    let active = true;
    const timer = setTimeout(() => {
      tripTimelapseCoverage(trips.map((t) => t.id))
        .then(
          (all) =>
            active && setTimelapses(new Map(all.map((c) => [c.tripId, c]))),
        )
        .catch((e) => console.error("tripTimelapseCoverage failed", e));
    }, 300);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [trips, jobs]);

  // Imports and deletes change the trips, and the AVI dialogs close when done.
  useEffect(() => {
    let active = true;
    listAviOriginals()
      .then((all) => active && setAvis(all))
      .catch((e) => console.error("listAviOriginals failed", e));
    return () => {
      active = false;
    };
  }, [trips, removingAvis, remaking]);

  useEffect(() => {
    let active = true;
    listCameraPreviews()
      .then((all) => active && setPreviews(all))
      .catch((e) => console.error("listCameraPreviews failed", e));
    return () => {
      active = false;
    };
  }, [trips, removingPreviews]);

  const tagsBySegment = useMemo(() => {
    const map = new Map<string, Tag[]>();
    for (const tag of tags) {
      if (!tag.segmentId) continue;
      const list = map.get(tag.segmentId);
      if (list) list.push(tag);
      else map.set(tag.segmentId, [tag]);
    }
    return map;
  }, [tags]);
  const tagsByTrip = useMemo(() => {
    const map = new Map<string, Tag[]>();
    for (const tag of tags) {
      if (tag.segmentId || !tag.tripId) continue;
      map.set(tag.tripId, [...(map.get(tag.tripId) ?? []), tag]);
    }
    return map;
  }, [tags]);
  const tagNames = useMemo(
    // Including active ones that no clip has any more, so they can be
    // turned off.
    () => [...new Set([...tags.map((t) => t.name), ...filter.tags])].sort(),
    [tags, filter.tags],
  );

  const rows = useMemo(
    () =>
      buildManageRows(
        trips,
        tagsBySegment,
        tagsByTrip,
        scans,
        filter,
        reclaimable ? reclaimableIds : null,
        sort,
      ),
    [trips, tagsBySegment, tagsByTrip, scans, filter, reclaimable, reclaimableIds, sort],
  );
  const clipFilter = filtersClips(filter);
  const filtered =
    isFiltering(filter) || (reclaimable && reclaimableIds !== null);
  const tickableTrips = useMemo(
    () => rows.filter((r) => r.wholeTripShown).map((r) => r.trip.id),
    [rows],
  );
  const shownClips = useMemo(
    () => rows.flatMap((r) => r.clips.map((c) => c.id)),
    [rows],
  );

  // Untick whatever the filter hides: a delete must never include
  // something that isn't in the table.
  useEffect(() => {
    // Tags arrive after the first render; until then a tag filter would
    // hide everything.
    if (clipFilter && tags.length === 0) return;
    useStore.setState((s) => {
      const nextTrips = keepVisible(s.selectedTripIds, tickableTrips);
      let nextClips = keepVisible(s.manage.clipIds, shownClips);
      // Trips may have been ticked in the sidebar meanwhile.
      if (nextTrips.size > 0 && nextClips.size > 0) nextClips = new Set();
      return {
        ...(nextTrips !== s.selectedTripIds && { selectedTripIds: nextTrips }),
        ...(nextClips !== s.manage.clipIds && {
          manage: { ...s.manage, clipIds: nextClips },
        }),
      };
    });
  }, [tickableTrips, shownClips, clipFilter, tags.length]);

  const setTripIds = (ids: Set<string>) =>
    useStore.setState({ selectedTripIds: ids });
  const setClipIds = (ids: Set<string>) => setManage({ clipIds: ids });
  const setFilter = (patch: Partial<ManageFilter>) =>
    setManage({ filter: { ...filter, ...patch } });

  function clearTicks() {
    setTripIds(new Set());
    setClipIds(new Set());
  }

  /** Tick or untick one row; with Shift, tick everything from the last
   *  clicked row to this one. */
  function tick(
    e: { nativeEvent: Event },
    id: string,
    order: string[],
    current: Set<string>,
    save: (ids: Set<string>) => void,
  ) {
    const range = (e.nativeEvent as unknown as MouseEvent).shiftKey;
    save(
      range
        ? new Set([...current, ...selectionRange(order, [anchorId], id)])
        : toggled(current, id),
    );
    setAnchorId(id);
  }

  // What the header checkbox stands for: clips while a filter picks clips
  // out of trips, whole trips otherwise.
  const all = clipFilter ? shownClips : tickableTrips;
  const ticked = clipFilter ? clipIds : tripIds;
  const allTicked = all.length > 0 && ticked.size === all.length;
  const allBlocked = clipFilter ? tripIds.size > 0 : clipIds.size > 0;

  const listedClips = useMemo(
    () =>
      rows
        .filter((r) => expanded.has(r.trip.id))
        .flatMap((r) => r.clips.map((c) => c.id)),
    [rows, expanded],
  );

  const items: DeleteItem[] = useMemo(() => {
    if (clipIds.size === 0) {
      return rows
        .filter((r) => tripIds.has(r.trip.id))
        .map((r) => ({ trip: r.trip, segments: r.trip.segments }));
    }
    return rows
      .map((r) => ({
        trip: r.trip,
        segments: r.clips.filter((c) => clipIds.has(c.id)),
      }))
      .filter((i) => i.segments.length > 0);
  }, [rows, tripIds, clipIds]);
  const withOriginals = items.filter((i) => !i.trip.archiveOnly);
  const tickedClips = items.flatMap((i) =>
    i.segments.filter((s) => !s.isTombstone),
  );

  function askTagChange(tag: UserApplicableTag, add: boolean) {
    // Fixed at open, so what is confirmed is what gets changed.
    const plan = planTagChange(items, tagsBySegment, tag.name, add);
    setTagging({ tag, add, plan });
  }

  async function changeTag() {
    if (!tagging) return;
    const { tag, add, plan } = tagging;
    await (add ? addUserTag : removeUserTag)(plan.changing, tag.name);
    // The change is made, so a failed refresh isn't a failed change.
    refreshTags().catch((e) => setError(String(e)));
    void refreshTripTagCounts();
  }

  function watchClip(trip: Trip, clip: Segment) {
    selectTrip(trip.id);
    // Let the trip change settle before picking the clip.
    setTimeout(() => useStore.getState().setActiveSegmentId(clip.id), 0);
  }

  const sortHeader = (key: ManageSortKey, label: string) => (
    <th className="px-2 py-2 text-left">
      <button
        className="uppercase tracking-wide hover:text-neutral-200"
        onClick={() =>
          setManage({
            sort: {
              key,
              descending: sort.key === key ? !sort.descending : true,
            },
          })
        }
      >
        {label} {sort.key === key && (sort.descending ? "↓" : "↑")}
      </button>
    </th>
  );

  const withoutVideo = avis.filter((a) => a.video === null).length;
  const removable = removablePreviews(previews);
  const lonePreviews = previews.filter((p) => p.video === null);

  return (
    <div className="flex h-full flex-col overflow-hidden bg-neutral-950 text-neutral-100">
      <header className="border-b border-neutral-800 px-4 py-3">
        <h1 className="text-lg font-semibold">Manage</h1>
        <p className="text-xs text-neutral-500">
          Tick trips to delete or tag them whole, or open a trip with ▸ to pick
          single segments. Shift-click ticks a range. Nothing changes until you
          confirm.
        </p>
      </header>

      {avis.some((a) => a.tooShort) && (
        <div className="flex items-center gap-3 border-b border-amber-900 bg-amber-950/60 px-4 py-2 text-xs text-amber-200">
          <span>
            {plural(avis.filter((a) => a.tooShort).length, "video")} in your
            library {avis.filter((a) => a.tooShort).length === 1 ? "is" : "are"}{" "}
            probably too short. An older version of Trip Viewer stopped at the
            first damaged spot in a recording. The AVI files still have the
            rest, so Trip Viewer can make the videos again. Don&apos;t delete
            these trips before that, because the AVI files would go too.
          </span>
          <button
            onClick={() => setRemaking(true)}
            className="ml-auto shrink-0 rounded-md bg-amber-700 px-3 py-1 text-white hover:bg-amber-600"
          >
            Make videos again…
          </button>
        </div>
      )}

      {avis.length > 0 && (
        <div className="flex items-center gap-3 border-b border-neutral-800 px-4 py-2 text-xs text-neutral-400">
          <span className="mr-auto">
            {plural(avis.length, "original AVI file")} from your camera{" "}
            {avis.length === 1 ? "takes" : "take"} up{" "}
            {formatBytes(sumAvis(avis).bytes)}.{" "}
            {removableAvis(avis).length > 0
              ? "Trip Viewer plays the MP4 copies it made, so you can remove the AVI files without losing any trips."
              : avis.some((a) => a.video)
                ? "Keep them until Trip Viewer has made the videos again."
                : `Trip Viewer has no MP4 of ${avis.length === 1 ? "it, so it" : "them, so they"} can only be deleted by hand, from the "AVI originals" folder.`}
            {withoutVideo > 0 &&
              removableAvis(avis).length > 0 &&
              ` ${withoutVideo} of them ${withoutVideo === 1 ? "has no MP4 and stays" : "have no MP4 and stay"}.`}
          </span>
          {withoutVideo > 0 && !avis.some((a) => a.tooShort) && (
            <button
              onClick={() => setRemaking(true)}
              className="shrink-0 rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800"
            >
              Make missing videos…
            </button>
          )}
          {removableAvis(avis).length > 0 && (
            <button
              onClick={() => setRemovingAvis(true)}
              className="shrink-0 rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800"
            >
              Remove AVI files…
            </button>
          )}
        </div>
      )}

      {previews.length > 0 && (
        <div className="flex items-center gap-3 border-b border-neutral-800 px-4 py-2 text-xs text-neutral-400">
          <span className="mr-auto">
            {plural(previews.length, "small preview video")} from your 70mai{" "}
            {previews.length === 1 ? "takes" : "take"} up{" "}
            {formatBytes(sumPreviews(previews).bytes)}. Older versions of Trip
            Viewer imported these with the full videos.{" "}
            {removable.length > 0 &&
              `You can remove ${lonePreviews.length > 0 ? `${removable.length} of them` : previews.length === 1 ? "it" : "them"} without losing any trips. `}
            {lonePreviews.length > 0 &&
              `Trip Viewer can't find or read the full ${lonePreviews.length === 1 ? "video" : "videos"} of ${lonePreviews[0].path.split(/[\\/]/).pop()}${lonePreviews.length > 1 ? ` and ${lonePreviews.length - 1} more` : ""}, so you can only delete ${lonePreviews.length === 1 ? "that one" : "those"} by hand, from your library's folder.`}
          </span>
          {removable.length > 0 && (
            <button
              onClick={() => setRemovingPreviews(true)}
              className="shrink-0 rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800"
            >
              Remove previews…
            </button>
          )}
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2 border-b border-neutral-800 px-4 py-2 text-xs">
        <input
          type="search"
          value={filter.text}
          onChange={(e) => setFilter({ text: e.target.value })}
          placeholder="Date, like dec 2026"
          aria-label="Filter by date"
          className="w-40 rounded border border-neutral-700 bg-neutral-900 px-2 py-1 text-neutral-200"
        />
        <select
          value={filter.maxMinutes ?? ""}
          onChange={(e) =>
            setFilter({ maxMinutes: Number(e.target.value) || null })
          }
          aria-label="Filter by length"
          className="rounded border border-neutral-700 bg-neutral-900 px-2 py-1 text-neutral-200"
        >
          <option value="">Any length</option>
          {LENGTHS.map((m) => (
            <option key={m} value={m}>
              Under {m} min
            </option>
          ))}
        </select>
        <FilterChip
          active={filter.unscanned}
          onClick={() => setFilter({ unscanned: !filter.unscanned })}
          title="Trips with footage no scan has looked at, so event and place tags may be missing"
        >
          Not scanned
        </FilterChip>
        <FilterChip
          active={reclaimable}
          onClick={() => setReclaimable(!reclaimable)}
          title="Trips whose timelapses are complete, so the originals can go"
        >
          Reclaimable
        </FilterChip>
        <FilterChip
          active={filter.hideKept}
          onClick={() => setFilter({ hideKept: !filter.hideKept })}
          title="Hide segments tagged Keep"
        >
          Hide Keep
        </FilterChip>
        {tagNames.length > 0 && (
          <span className="ml-1 text-neutral-500">Segments tagged</span>
        )}
        {tagNames.map((name) => {
          const active = filter.tags.includes(name);
          const colors = CATEGORY_COLORS[categoryForTag(name)];
          return (
            <button
              key={name}
              aria-pressed={active}
              onClick={() =>
                setFilter({
                  tags: active
                    ? filter.tags.filter((t) => t !== name)
                    : [...filter.tags, name],
                })
              }
              className={clsx(
                "rounded px-1.5 py-0.5 hover:brightness-125",
                active
                  ? [colors.bg, colors.text, "ring-1 ring-inset ring-white/20"]
                  : "bg-neutral-900 text-neutral-500",
              )}
            >
              {displayNameForTag(name, placesById)}
            </button>
          );
        })}
        {filtered && (
          <button
            onClick={() => {
              setManage({ filter: NO_FILTER });
              setReclaimable(false);
            }}
            className="rounded px-2 py-1 text-neutral-400 hover:text-neutral-100"
          >
            Clear filters
          </button>
        )}
      </div>

      <div className="flex-1 overflow-auto">
        <table className="w-full text-sm">
          <thead className="sticky top-0 z-10 bg-neutral-900 text-xs uppercase tracking-wide text-neutral-400">
            <tr>
              <th className="w-8 px-3 py-2 text-left">
                <input
                  type="checkbox"
                  checked={allTicked}
                  ref={(el) => {
                    if (el) el.indeterminate = ticked.size > 0 && !allTicked;
                  }}
                  disabled={all.length === 0 || allBlocked}
                  title={
                    allBlocked
                      ? "Clear the current ticks first"
                      : clipFilter
                        ? `Tick all ${plural(all.length, "matching segment")}`
                        : `Tick all ${plural(all.length, "trip")}${filtered ? " shown" : ""}`
                  }
                  onChange={() =>
                    (clipFilter ? setClipIds : setTripIds)(
                      new Set(allTicked ? [] : all),
                    )
                  }
                />
              </th>
              {sortHeader("start", "Trip")}
              {sortHeader("duration", "Length")}
              {sortHeader("size", "Size")}
              <th className="px-2 py-2 text-left">Timelapses</th>
              <th className="px-2 py-2 text-left">Segments</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <TripRows
                key={row.trip.id}
                row={row}
                timelapses={timelapses.get(row.trip.id)}
                archiveBytes={
                  row.trip.archiveOnly
                    ? jobs
                        .filter((j) => j.tripId === row.trip.id)
                        .reduce((n, j) => n + (j.outputSizeBytes ?? 0), 0)
                    : null
                }
                problem={undeleted[row.trip.id]}
                open={expanded.has(row.trip.id)}
                clipFilter={clipFilter}
                tripTicked={tripIds.has(row.trip.id)}
                anyTripTicked={tripIds.size > 0}
                clipIds={clipIds}
                tagsBySegment={tagsBySegment}
                tripTags={tagsByTrip.get(row.trip.id) ?? NO_TAGS}
                onToggleOpen={() =>
                  setManage({ expanded: toggled(expanded, row.trip.id) })
                }
                onTickTrip={(e) =>
                  tick(e, row.trip.id, tickableTrips, tripIds, setTripIds)
                }
                onTickClip={(e, id) =>
                  tick(e, id, listedClips, clipIds, setClipIds)
                }
                onTickClips={(ids, on) => {
                  const next = new Set(clipIds);
                  for (const id of ids) {
                    if (on) next.add(id);
                    else next.delete(id);
                  }
                  setClipIds(next);
                }}
                onWatchTrip={() => selectTrip(row.trip.id)}
                onWatchClip={(clip) => watchClip(row.trip, clip)}
              />
            ))}
          </tbody>
        </table>
        {rows.length === 0 && (
          <p className="p-8 text-center text-sm text-neutral-500">
            {trips.length === 0
              ? "No trips loaded. Open a folder to begin."
              : "No trips match these filters."}
          </p>
        )}
      </div>

      {error && (
        <p className="bg-red-950 px-4 py-1 text-xs text-red-300">{error}</p>
      )}

      <footer className="flex min-h-12 flex-wrap items-center gap-2 border-t border-neutral-800 bg-neutral-900 px-4 py-2 text-sm">
        {items.length === 0 ? (
          <span className="text-neutral-500">
            {clipFilter
              ? `${plural(shownClips.length, "segment")} in ${plural(rows.length, "trip")} match. Nothing ticked.`
              : `${plural(rows.length, "trip")}. Nothing ticked.`}
          </span>
        ) : (
          <>
            <span className="font-medium text-sky-200">
              {clipIds.size > 0
                ? `${plural(clipIds.size, "segment")} in ${plural(items.length, "trip")} ticked`
                : `${plural(items.length, "trip")} ticked`}
            </span>
            <button
              onClick={clearTicks}
              className="rounded px-2 py-0.5 text-xs text-neutral-400 hover:text-neutral-100"
            >
              Clear
            </button>
            <div className="ml-auto flex gap-2">
              <TagMenu
                label="Add tag"
                tags={userTags}
                disabled={tickedClips.length === 0}
                onPick={(tag) => askTagChange(tag, true)}
              />
              <TagMenu
                label="Remove tag"
                tags={userTags}
                disabled={tickedClips.length === 0}
                onPick={(tag) => askTagChange(tag, false)}
              />
              {clipIds.size > 0 ? (
                <button
                  onClick={() => setDeleting({ kind: "clips", items })}
                  className="rounded-md bg-red-700 px-3 py-1 text-white hover:bg-red-600"
                >
                  Delete {plural(clipIds.size, "segment")}…
                </button>
              ) : (
                <>
                  <button
                    onClick={() =>
                      setDeleting({ kind: "originals", items: withOriginals })
                    }
                    disabled={withOriginals.length === 0}
                    title="Free up space: trash the originals, keep the timelapses"
                    className="rounded-md bg-amber-800 px-3 py-1 text-amber-100 hover:bg-amber-700 disabled:cursor-not-allowed disabled:bg-neutral-800 disabled:text-neutral-500"
                  >
                    Delete originals…
                  </button>
                  <button
                    onClick={() => setDeleting({ kind: "trips", items })}
                    title="Trash the originals and the timelapses"
                    className="rounded-md bg-red-700 px-3 py-1 text-white hover:bg-red-600"
                  >
                    Delete {plural(items.length, "trip")}…
                  </button>
                </>
              )}
            </div>
          </>
        )}
      </footer>

      {tagging && (
        <ConfirmTagDialog
          {...tagging}
          onConfirm={changeTag}
          onClose={() => setTagging(null)}
        />
      )}
      {remaking && (
        <RemakeVideosDialog
          avis={avisToRemake(avis)}
          onClose={() => setRemaking(false)}
        />
      )}
      {removingAvis && (
        <RemoveAvisDialog
          avis={avis}
          onClose={() => {
            setRemovingAvis(false);
            void useStore.getState().refreshLibrarySummary();
          }}
        />
      )}
      {removingPreviews && (
        <RemovePreviewsDialog
          previews={previews}
          onClose={() => setRemovingPreviews(false)}
        />
      )}
      {deleting && (
        <ConfirmDeleteDialog
          kind={deleting.kind}
          items={deleting.items}
          onDeleted={() =>
            void refreshTags().catch((e) => setError(String(e)))
          }
          onClose={() => setDeleting(null)}
        />
      )}
    </div>
  );
}

function FilterChip({
  active,
  onClick,
  title,
  children,
}: {
  active: boolean;
  onClick: () => void;
  title: string;
  children: string;
}) {
  return (
    <button
      onClick={onClick}
      title={title}
      aria-pressed={active}
      className={clsx(
        "rounded-full border px-2 py-0.5",
        active
          ? "border-sky-600 bg-sky-950 text-sky-200"
          : "border-neutral-700 text-neutral-400 hover:text-neutral-200",
      )}
    >
      {children}
    </button>
  );
}

function TagMenu({
  label,
  tags,
  disabled,
  onPick,
}: {
  label: string;
  tags: UserApplicableTag[];
  disabled: boolean;
  onPick: (tag: UserApplicableTag) => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    function onPointerDown(e: PointerEvent) {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    }
    document.addEventListener("pointerdown", onPointerDown);
    return () => document.removeEventListener("pointerdown", onPointerDown);
  }, [open]);

  return (
    <div className="relative" ref={root}>
      <button
        onClick={() => setOpen(!open)}
        disabled={disabled || tags.length === 0}
        className="rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800 disabled:cursor-not-allowed disabled:text-neutral-600"
      >
        {label} ▾
      </button>
      {open && (
        <div className="absolute bottom-full right-0 z-20 mb-1 min-w-[10rem] rounded-md border border-neutral-700 bg-neutral-900 py-1 shadow-lg">
          {tags.map((t) => (
            <button
              key={t.name}
              onClick={() => {
                setOpen(false);
                onPick(t);
              }}
              title={t.description}
              className="flex w-full items-center gap-2 px-3 py-1 text-left text-neutral-200 hover:bg-neutral-800"
            >
              <span
                className={clsx(
                  "h-2 w-2 rounded-full",
                  CATEGORY_COLORS[t.category].band,
                )}
                aria-hidden
              />
              {t.displayName}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function TimelapseCell({
  row,
  coverage,
}: {
  row: ManageRow;
  coverage: TripCoverage | undefined;
}) {
  if (row.trip.archiveOnly) {
    return <span className="text-amber-300">Only copy left</span>;
  }
  if (!coverage) return <span className="text-neutral-600">…</span>;
  const done = coverage.expected - coverage.missing.length;
  return (
    <span
      className={
        isComplete(coverage) ? "text-emerald-300" : "text-neutral-400"
      }
      title={
        isComplete(coverage)
          ? "Complete: the originals can go without losing the trip"
          : done === coverage.expected
            ? `The originals are the only full copy. ${describeMissing(coverage).join(". ")}.`
            : "Missing or out of date: the originals are the only full copy"
      }
    >
      {done}/{coverage.expected}
    </span>
  );
}

function TripRows({
  row,
  timelapses,
  archiveBytes,
  problem,
  open,
  clipFilter,
  tripTicked,
  anyTripTicked,
  clipIds,
  tagsBySegment,
  tripTags,
  onToggleOpen,
  onTickTrip,
  onTickClip,
  onTickClips,
  onWatchTrip,
  onWatchClip,
}: {
  row: ManageRow;
  timelapses: TripCoverage | undefined;
  /** Size of the timelapses, for trips that have nothing else. */
  archiveBytes: number | null;
  problem: string | undefined;
  open: boolean;
  clipFilter: boolean;
  tripTicked: boolean;
  anyTripTicked: boolean;
  clipIds: Set<string>;
  tagsBySegment: Map<string, Tag[]>;
  tripTags: Tag[];
  onToggleOpen: () => void;
  onTickTrip: (e: { nativeEvent: Event }) => void;
  onTickClip: (e: { nativeEvent: Event }, id: string) => void;
  onTickClips: (ids: string[], on: boolean) => void;
  onWatchTrip: () => void;
  onWatchClip: (clip: Segment) => void;
}) {
  const { trip, clips } = row;
  const label = formatTripStart(trip.startTime);
  const tickedHere = clips.filter((c) => clipIds.has(c.id)).length;
  const allHere = clips.length > 0 && tickedHere === clips.length;
  return (
    <>
      <tr
        className={clsx(
          "border-t border-neutral-900",
          tripTicked ? "bg-sky-950/40" : "hover:bg-neutral-900",
        )}
      >
        <td className="px-3 py-1.5">
          <input
            type="checkbox"
            checked={tripTicked}
            disabled={!row.wholeTripShown || clipIds.size > 0}
            aria-label={`Tick trip ${label}`}
            title={
              !row.wholeTripShown
                ? "The filter hides some of this trip's segments. Clear it to tick the whole trip."
                : clipIds.size > 0
                  ? "Segments are ticked. Clear them to tick whole trips."
                  : undefined
            }
            onChange={onTickTrip}
          />
        </td>
        <td className="px-2 py-1.5">
          <button
            onClick={onToggleOpen}
            disabled={row.totalClips === 0}
            aria-expanded={open}
            aria-label={`Segments of ${label}`}
            className="mr-1 w-5 text-neutral-400 hover:text-neutral-100 disabled:invisible"
          >
            {open ? "▾" : "▸"}
          </button>
          <button
            onClick={onWatchTrip}
            title="Watch this trip"
            className="text-neutral-200 hover:text-sky-300"
          >
            {label}
          </button>
          {problem && (
            <span
              className="ml-2 rounded-sm bg-red-950 px-1.5 py-0.5 text-xs text-red-300"
              title={problem}
            >
              Couldn&apos;t delete everything
            </span>
          )}
        </td>
        <td className="px-2 py-1.5 text-neutral-400">
          {formatLength(row.durationS)}
        </td>
        <td className="px-2 py-1.5 text-neutral-400">
          {formatBytes(archiveBytes ?? row.bytes)}
        </td>
        <td className="px-2 py-1.5">
          <TimelapseCell row={row} coverage={timelapses} />
        </td>
        <td className="px-2 py-1.5 text-xs text-neutral-400">
          <span className="flex flex-wrap items-center gap-x-3">
            {row.totalClips > 0 && (
              <span>
                {clipFilter
                  ? `${clips.length} of ${row.totalClips} match`
                  : plural(row.totalClips, "segment")}
              </span>
            )}
            {tripTags.map((tag) => (
              <TagBadge key={tag.id ?? tag.name} tag={tag} compact />
            ))}
            {clipFilter && clips.length > 0 && (
              <button
                disabled={anyTripTicked}
                onClick={() =>
                  onTickClips(
                    clips.map((c) => c.id),
                    !allHere,
                  )
                }
                className="text-sky-300 hover:text-sky-200 disabled:text-neutral-600"
              >
                {allHere ? "Untick" : "Tick"} {clips.length}
              </button>
            )}
            {tickedHere > 0 && (
              <span className="text-sky-200">{tickedHere} ticked</span>
            )}
            {row.keptCount > 0 && (
              <span className={CATEGORY_COLORS.user.text}>
                {row.keptCount} Keep
              </span>
            )}
            {row.eventCount > 0 && (
              <span className={CATEGORY_COLORS.event.text}>
                {plural(row.eventCount, "event")}
              </span>
            )}
            {(row.scan === "none" || row.scan === "partial") && (
              <span
                className="text-amber-400"
                title="No scan has looked at some of this footage, so event and place tags may be missing"
              >
                ⚠ {row.scan === "none" ? "Not scanned" : "Partly scanned"}
              </span>
            )}
          </span>
        </td>
      </tr>
      {open &&
        clips.map((clip) => (
          <tr
            key={clip.id}
            className={clsx(
              "text-xs",
              tripTicked || clipIds.has(clip.id)
                ? "bg-sky-950/40"
                : "bg-neutral-900/40 hover:bg-neutral-900",
            )}
          >
            <td />
            <td className="py-1 pl-9 pr-2">
              <label className="mr-2 inline-flex cursor-pointer align-middle">
                <input
                  type="checkbox"
                  checked={tripTicked || clipIds.has(clip.id)}
                  disabled={anyTripTicked}
                  aria-label={`Tick segment ${formatTripStart(clip.startTime)}`}
                  title={
                    anyTripTicked
                      ? "Whole trips are ticked. Clear them to tick single segments."
                      : undefined
                  }
                  onChange={(e) => onTickClip(e, clip.id)}
                />
              </label>
              <button
                onClick={() => onWatchClip(clip)}
                title="Watch this segment"
                className="text-neutral-300 hover:text-sky-300"
              >
                {formatTripStart(clip.startTime)}
              </button>
            </td>
            <td className="px-2 py-1 text-neutral-500">
              {formatLength(clip.durationS)}
            </td>
            <td className="px-2 py-1 text-neutral-500">
              {formatBytes(clip.sizeBytes)}
            </td>
            <td />
            <td className="px-2 py-1">
              <span className="flex flex-wrap gap-1">
                {(tagsBySegment.get(clip.id) ?? NO_TAGS).map((tag) => (
                  <TagBadge
                    key={tag.id ?? `${tag.name}-${tag.source}`}
                    tag={tag}
                    compact
                  />
                ))}
              </span>
            </td>
          </tr>
        ))}
    </>
  );
}
