import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import type { UserApplicableTag } from "../../ipc/tags";
import { formatTripStart } from "../../utils/format";
import type { TagPlan } from "../../utils/tagPlan";
import { plural } from "../../utils/tripSummary";

interface Props {
  tag: UserApplicableTag;
  add: boolean;
  plan: TagPlan;
  /** Applies the change. A rejection is shown here. */
  onConfirm: () => Promise<void>;
  onClose: () => void;
}

/** Shows which segments a tag change covers, since some of the ticked ones
 *  can be scrolled out of view. */
export function ConfirmTagDialog({ tag, add, plan, onConfirm, onClose }: Props) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !busy) onClose();
    }
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [busy, onClose]);

  const count = plan.changing.length;
  const unchanged = plan.segmentCount - count;
  const title = add
    ? `Add ${tag.displayName} to ${plural(plan.segmentCount, "segment")}?`
    : `Remove ${tag.displayName} from ${plural(plan.segmentCount, "segment")}?`;

  async function confirm() {
    setBusy(true);
    setProblem(null);
    try {
      await onConfirm();
      onClose();
    } catch (e) {
      setProblem(
        `Couldn't change the tag: ${e instanceof Error ? e.message : String(e)}`,
      );
      setBusy(false);
    }
  }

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
        <h2 className="text-base font-semibold text-sky-200">{title}</h2>

        <ul className="max-h-32 shrink-0 overflow-y-auto rounded-md bg-neutral-950 px-2 py-1 text-xs text-neutral-400">
          {plan.trips.map(({ item, count: ticked }) => (
            <li key={item.trip.id}>
              {formatTripStart(item.trip.startTime)}
              {" · "}
              {plural(ticked, "segment")}
            </li>
          ))}
        </ul>

        {unchanged > 0 && (
          <p className="text-xs text-neutral-500">
            {count === 0
              ? `Nothing to change: ${add ? "all of them already have" : "none of them have"} this tag.`
              : `${plural(count, "segment")} will change. The other ${unchanged} already ${add ? "have" : "lack"} this tag.`}
          </p>
        )}
        {!add && tag.name === "keep" && count > 0 && (
          <p className="rounded-md bg-amber-950 px-2 py-2 text-xs text-amber-200">
            Without Keep, deleting these segments no longer asks for the extra
            tick that protects them.
          </p>
        )}
        {problem && (
          <p className="rounded-md bg-red-950 px-2 py-1 text-xs text-red-300">
            {problem}
          </p>
        )}

        <div className="flex justify-end gap-2">
          <button
            onClick={onClose}
            disabled={busy}
            className="rounded-md px-3 py-1 text-neutral-300 hover:bg-neutral-800"
          >
            Cancel
          </button>
          <button
            onClick={() => void confirm()}
            disabled={busy || count === 0}
            className="rounded-md bg-sky-700 px-3 py-1 text-white hover:bg-sky-600 disabled:cursor-not-allowed disabled:bg-neutral-800 disabled:text-neutral-500"
          >
            {add ? "Add tag" : "Remove tag"}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}
