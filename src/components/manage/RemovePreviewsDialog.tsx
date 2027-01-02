import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { type CameraPreview, removeCameraPreviews } from "../../ipc/library";
import { removablePreviews, sumPreviews } from "../../utils/cameraPreviews";
import { formatBytes } from "../../utils/format";
import { plural } from "../../utils/tripSummary";

interface Props {
  previews: CameraPreview[];
  onClose: () => void;
}

/** Frees the space of old previews. The backend checks that each one's full
 *  video can be read before it goes. */
export function RemovePreviewsDialog({ previews, onClose }: Props) {
  // Fixed at open, so the numbers don't change while files disappear.
  const [total] = useState(() => sumPreviews(removablePreviews(previews)));
  const [left] = useState(() => previews.filter((p) => p.video === null));
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<string | null>(null);

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !busy) onClose();
    }
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [busy, onClose]);

  async function run() {
    setBusy(true);
    try {
      const { removed, failures } = await removeCameraPreviews();
      if (removed === total.count && failures.length === 0) return onClose();
      setResult(
        [
          `${plural(removed, "preview")} moved to the trash.`,
          failures.length > 0 &&
            `${plural(failures.length, "preview")} couldn't be moved to the trash: ${failures[0].message}`,
          removed + failures.length < total.count &&
            "The rest stayed, because their full videos can't be read.",
        ]
          .filter(Boolean)
          .join(" "),
      );
    } catch (e) {
      setResult(e instanceof Error ? e.message : String(e));
    }
    setBusy(false);
  }

  const title = `Remove ${plural(total.count, "preview")}?`;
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
        <h2 className="text-base font-semibold text-amber-300">{title}</h2>
        <p>
          Your 70mai makes a small copy of every front video. Trip Viewer plays
          the full videos and never shows these copies.
        </p>
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
          <dt className="text-red-300">Goes</dt>
          <dd>
            {plural(total.count, "small preview video")} (
            {formatBytes(total.bytes)})
          </dd>
          <dt className="text-emerald-300">Stays</dt>
          <dd>
            All your trips, with their full videos, timelapses and tags
            {left.length > 0 && (
              <div className="text-xs text-neutral-500">
                Also {plural(left.length, "preview")} without a full video that
                can be read, such as {left[0].path}
              </div>
            )}
          </dd>
        </dl>
        <p className="text-xs text-neutral-500">
          Files go to the system trash. You can restore them until it is
          emptied.
        </p>
        {result && (
          <p className="rounded-md bg-amber-950 px-2 py-2 text-xs text-amber-200">
            {result}
          </p>
        )}
        <div className="flex items-center justify-end gap-2">
          <button
            onClick={onClose}
            disabled={busy}
            className="rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800 disabled:cursor-not-allowed disabled:opacity-50"
          >
            {result ? "Close" : "Cancel"}
          </button>
          {!result && (
            <button
              onClick={() => void run()}
              disabled={busy}
              className="rounded-md bg-red-700 px-3 py-1 text-white hover:bg-red-600 disabled:cursor-not-allowed disabled:bg-neutral-700"
            >
              {busy ? "Removing…" : `Remove ${plural(total.count, "preview")}`}
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
