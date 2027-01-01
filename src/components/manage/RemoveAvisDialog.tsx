import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { type AviOriginal, removeAviOriginal } from "../../ipc/library";
import { removableAvis, sumAvis } from "../../utils/aviOriginals";
import { formatBytes } from "../../utils/format";
import { plural } from "../../utils/tripSummary";

interface Props {
  avis: AviOriginal[];
  onClose: () => void;
}

/** Frees the space of AVI files that the library has an MP4 of. The backend
 *  compares each file with its video before it goes. */
export function RemoveAvisDialog({ avis, onClose }: Props) {
  // Fixed at open, so the numbers don't change while files disappear.
  const [removable] = useState(() => removableAvis(avis));
  const [unmatched] = useState(() => avis.filter((a) => a.video === null));
  const [tooShort] = useState(() => avis.filter((a) => a.tooShort));
  const [done, setDone] = useState<number | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const stop = useRef(false);
  const busy = done !== null && result === null;
  const total = sumAvis(removable);

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !busy) onClose();
    }
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [busy, onClose]);

  async function run() {
    let removed = 0;
    let different = 0;
    const errors: string[] = [];
    setDone(0);
    for (const [i, avi] of removable.entries()) {
      if (stop.current) break;
      try {
        if (await removeAviOriginal(avi.name)) removed++;
        else different++;
      } catch (e) {
        errors.push(e instanceof Error ? e.message : String(e));
      }
      setDone(i + 1);
    }
    if (removed === removable.length) return onClose();
    setResult(
      [
        `${plural(removed, "AVI file")} moved to the trash.`,
        stop.current && "You stopped before the rest.",
        different > 0 &&
          `${plural(different, "file")} stayed, because no working video in your library holds everything that is in the file. That is normal for damaged recordings.`,
        errors.length > 0 &&
          `${plural(errors.length, "file")} couldn't be moved to the trash: ${errors[0]}`,
      ]
        .filter(Boolean)
        .join(" "),
    );
  }

  const title = `Remove ${plural(removable.length, "AVI file")}?`;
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
          Your camera records AVI files, which Trip Viewer can&apos;t play. It
          made an MP4 of each one with the same picture quality, and that is
          what you watch.
        </p>
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
          <dt className="text-red-300">Goes</dt>
          <dd>
            {plural(total.count, "original AVI file")} (
            {formatBytes(total.bytes)})
          </dd>
          <dt className="text-emerald-300">Stays</dt>
          <dd>
            All your trips, with their videos, timelapses and tags
            {unmatched.length > 0 && (
              <div className="text-xs text-neutral-500">
                Also {plural(unmatched.length, "AVI file")} without an MP4 in
                your library, in the &quot;AVI originals&quot; folder
              </div>
            )}
            {tooShort.length > 0 && (
              <div className="text-xs text-neutral-500">
                Also {plural(tooShort.length, "AVI file")} whose video is too
                short
              </div>
            )}
          </dd>
        </dl>
        <p className="text-xs text-neutral-500">
          Each AVI is first compared with its MP4, which can take a while for a
          large library. Files go to the system trash. You can restore them
          until it is emptied.
        </p>
        {result && (
          <p className="rounded-md bg-amber-950 px-2 py-2 text-xs text-amber-200">
            {result}
          </p>
        )}
        <div className="flex items-center justify-end gap-2">
          {busy && (
            <span className="mr-auto text-xs text-neutral-400">
              {done} of {removable.length} done
            </span>
          )}
          <button
            onClick={() => {
              if (busy) stop.current = true;
              else onClose();
            }}
            className="rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800"
          >
            {busy ? "Stop" : result ? "Close" : "Cancel"}
          </button>
          {!result && (
            <button
              onClick={() => void run()}
              disabled={busy}
              className="rounded-md bg-red-700 px-3 py-1 text-white hover:bg-red-600 disabled:cursor-not-allowed disabled:bg-neutral-700"
            >
              {busy ? "Removing…" : `Remove ${plural(removable.length, "AVI file")}`}
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
