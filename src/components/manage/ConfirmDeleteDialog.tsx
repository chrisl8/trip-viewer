import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import clsx from "clsx";
import { listAviOriginals, listCameraPreviews } from "../../ipc/library";
import { listScanCoverage } from "../../ipc/scanner";
import { getAllTags } from "../../ipc/tags";
import { tripTimelapseCoverage } from "../../ipc/timelapse";
import { useStore } from "../../state/store";
import type { Segment, Trip } from "../../types/model";
import {
  type DeleteFacts,
  type DeleteItem,
  type DeleteKind,
  planDelete,
} from "../../utils/deletePlan";
import { formatBytes, formatTripStart } from "../../utils/format";
import { plural } from "../../utils/tripSummary";

interface Props {
  kind: DeleteKind;
  items: DeleteItem[];
  onClose: () => void;
  /** Called once the delete has run, even if some files failed. */
  onDeleted?: () => void;
}

function describeSegments(kind: DeleteKind, trip: Trip, chosen: Segment[]) {
  if (trip.archiveOnly) return "timelapses only";
  const total = trip.segments.filter((s) => !s.isTombstone).length;
  return kind === "clips"
    ? `${chosen.length} of ${plural(total, "segment")}`
    : plural(total, "segment");
}

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * The one confirmation for every delete in the app. Shows what goes, what
 * stays and what to watch out for, then does the deleting. The backend
 * enforces the tick for Keep clips; for incomplete timelapses it does so
 * whenever the timelapses would be all that's left.
 */
export function ConfirmDeleteDialog({
  kind,
  items: requested,
  onClose,
  onDeleted,
}: Props) {
  // Fixed at open, so the summary doesn't change while trips disappear.
  const [items] = useState(requested);
  const [facts, setFacts] = useState<DeleteFacts | null>(null);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [accepted, setAccepted] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [allJobs] = useState(() => useStore.getState().timelapseJobs);
  const { deleteClips, deleteOriginalsForTrips, deleteTripsCompletely } =
    useStore.getState();

  useEffect(() => {
    let active = true;
    Promise.all([
      tripTimelapseCoverage(items.map((i) => i.trip.id)),
      getAllTags(),
      // Only used for a warning, so a failure here doesn't block.
      listScanCoverage().catch(() => []),
      listAviOriginals(),
      listCameraPreviews(),
    ])
      .then(([timelapses, tags, scans, avis, previews]) => {
        if (!active) return;
        const tagged = (name: string) =>
          new Set(
            tags.flatMap((t) =>
              t.name === name && t.segmentId ? [t.segmentId] : [],
            ),
          );
        setFacts({
          timelapses,
          scans,
          avis,
          previews,
          keptIds: tagged("keep"),
          eventIds: tagged("event"),
          library: useStore.getState().trips,
        });
      })
      .catch((e) => active && setCheckError(errorText(e)));
    return () => {
      active = false;
    };
  }, [items]);

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !busy) onClose();
    }
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [busy, onClose]);

  const plan = facts && planDelete(kind, items, facts, accepted);
  const shown = plan?.items ?? items;
  const clipCount = shown.reduce((n, i) => n + i.segments.length, 0);
  const what =
    kind === "clips" ? plural(clipCount, "segment") : plural(shown.length, "trip");
  const title =
    kind === "originals" ? `Delete originals of ${what}?` : `Delete ${what}?`;

  const tripIds = new Set(shown.map((i) => i.trip.id));
  const timelapses = allJobs.filter(
    (j) => tripIds.has(j.tripId) && j.outputPath !== null,
  );
  const timelapseBytes = timelapses.every((j) => j.outputSizeBytes != null)
    ? timelapses.reduce((n, j) => n + (j.outputSizeBytes ?? 0), 0)
    : null;
  const size = (bytes: number | null) =>
    bytes === null ? "" : ` (${formatBytes(bytes)})`;

  async function onConfirm() {
    if (!plan || plan.blocked) return;
    setBusy(true);
    try {
      const ids = plan.items.map((i) => i.trip.id);
      const { failures } = await (kind === "trips"
        ? deleteTripsCompletely(ids, accepted)
        : kind === "originals"
          ? deleteOriginalsForTrips(ids, accepted)
          : deleteClips(
              plan.items.flatMap((i) => i.segments.map((s) => s.id)),
              accepted,
            ));
      onDeleted?.();
      if (failures.length === 0) onClose();
      else {
        const refused = failures.filter((f) => !f.path);
        const stuck = failures.length - refused.length;
        setProblem(
          [
            stuck > 0 &&
              `${plural(stuck, "file")} couldn't be moved to the trash and ${stuck === 1 ? "stays" : "stay"} in the library, so you can try again: ${failures.find((f) => f.path)!.message}.`,
            refused.length > 0 &&
              `${plural(refused.length, "trip")} ${refused.length === 1 ? "was" : "were"} left alone: ${refused[0].message}.`,
          ]
            .filter(Boolean)
            .join(" "),
        );
      }
    } catch (e) {
      setProblem(errorText(e));
    } finally {
      setBusy(false);
    }
  }

  // On <body>, because callers may be faded out or scrolled away.
  return createPortal(
    <div
      className="fixed inset-0 z-40 flex items-center justify-center bg-black/60"
      onClick={() => !busy && onClose()}
    >
      <div
        role="dialog"
        aria-label={title}
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[90vh] w-[30rem] flex-col gap-3 overflow-y-auto rounded-md border border-neutral-700 bg-neutral-900 p-4 text-sm text-neutral-300"
      >
        <h2
          className={clsx(
            "text-base font-semibold",
            kind === "trips" ? "text-red-300" : "text-amber-300",
          )}
        >
          {title}
        </h2>

        <ul className="max-h-32 shrink-0 overflow-y-auto rounded-md bg-neutral-950 px-2 py-1 text-xs text-neutral-400">
          {shown.map(({ trip, segments }) => (
            <li key={trip.id}>
              {formatTripStart(trip.startTime)}
              {" · "}
              {describeSegments(kind, trip, segments)}
            </li>
          ))}
        </ul>

        {plan && (
          <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
            <dt className="text-red-300">Goes</dt>
            <dd>
              {plan.fileCount > 0 && (
                <div>
                  {plural(plan.segmentCount, "segment")}
                  {size(plan.bytes)}
                  <div className="text-xs text-neutral-500">
                    {plural(plan.fileCount, plan.avis.count > 0 ? "video file" : "original video file")}
                    {plan.fileCount > plan.segmentCount &&
                      ", since each camera records its own"}
                  </div>
                </div>
              )}
              {plan.avis.count > 0 && (
                <div>
                  {plural(plan.avis.count, "original AVI file")}
                  {size(plan.avis.bytes)}
                  <div className="text-xs text-neutral-500">
                    The recordings these videos were made from
                  </div>
                </div>
              )}
              {plan.previews.count > 0 && (
                <div>
                  {plural(plan.previews.count, "preview video")}
                  {size(plan.previews.bytes)}
                  <div className="text-xs text-neutral-500">
                    Small copies that the camera made of these videos
                  </div>
                </div>
              )}
              {kind === "trips" && timelapses.length > 0 && (
                <div>
                  {plural(timelapses.length, "timelapse")}
                  {size(timelapseBytes)}
                </div>
              )}
              <div>
                {kind === "trips"
                  ? "The trips' library entries and tags"
                  : timelapses.length > 0
                    ? "The tags on these segments, except places"
                    : "The tags on these segments"}
              </div>
            </dd>
            <dt className="text-emerald-300">Stays</dt>
            <dd>
              {kind === "trips"
                ? timelapses.length > 0
                  ? "Nothing. To keep the timelapses, use Delete originals instead."
                  : "Nothing"
                : timelapses.length > 0
                  ? `${plural(timelapses.length, "timelapse")}, still playable`
                  : kind === "clips"
                    ? "The segments you didn't tick"
                    : "Nothing: there are no timelapses"}
            </dd>
          </dl>
        )}

        {plan && plan.warnings.length > 0 && (
          <ul className="space-y-1 rounded-md bg-amber-950 px-2 py-2 text-xs text-amber-200">
            {plan.warnings.map((w) => (
              <li key={w}>{w}</li>
            ))}
          </ul>
        )}

        {plan && plan.risks.length > 0 && (
          <div className="rounded-md bg-red-950 px-2 py-2 text-xs text-red-200">
            <ul className="space-y-1">
              {plan.risks.map((r) => (
                <li key={r}>{r}</li>
              ))}
            </ul>
            <label className="mt-2 flex cursor-pointer items-start gap-2 font-semibold">
              <input
                type="checkbox"
                checked={accepted}
                disabled={busy || problem !== null}
                onChange={(e) => setAccepted(e.target.checked)}
                className="mt-0.5"
              />
              Delete anyway. I accept losing this footage.
            </label>
            {plan.skipped > 0 && (
              <p className="mt-1">
                Without the tick, {plural(plan.skipped, "trip")} will be
                skipped.
              </p>
            )}
          </div>
        )}

        {!facts && !checkError && (
          <p className="text-xs text-neutral-500">Checking what is at risk…</p>
        )}
        {checkError && (
          <p className="rounded-md bg-red-950 px-2 py-1 text-xs text-red-300">
            Couldn&apos;t check what is at risk, so nothing can be deleted:{" "}
            {checkError}
          </p>
        )}
        {problem && (
          <p className="rounded-md bg-red-950 px-2 py-1 text-xs text-red-300">
            {problem}
          </p>
        )}

        <p className="text-xs text-neutral-500">
          Files go to the system trash. You can restore them until it is
          emptied.
        </p>

        <div className="flex justify-end gap-2">
          <button
            onClick={onClose}
            disabled={busy}
            className="rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800"
          >
            {problem ? "Close" : "Cancel"}
          </button>
          {!problem && (
            <button
              onClick={() => void onConfirm()}
              disabled={busy || !plan || plan.blocked}
              className="rounded-md bg-red-700 px-3 py-1 text-white hover:bg-red-600 disabled:cursor-not-allowed disabled:bg-neutral-700"
            >
              {busy
                ? "Deleting…"
                : kind === "originals"
                  ? `Delete originals of ${what}`
                  : `Delete ${what}`}
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
