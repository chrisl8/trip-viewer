import { useState } from "react";
import { createPortal } from "react-dom";
import { deleteToTrash, repairClip } from "../../ipc/issues";
import { basename } from "../../utils/format";
import { plural } from "../../utils/tripSummary";

interface Result {
  path: string;
  /** Null if the repair failed. */
  seconds: number | null;
  original: string | null;
  problem: string | null;
}

interface Props {
  paths: string[];
  /** Called with whether any clip was repaired. */
  onClose: (repaired: boolean) => void;
}

/** Repairs clips the camera was interrupted in, then asks what to do with the
 *  unfinished files. */
export function RepairDialog({ paths, onClose }: Props) {
  const [step, setStep] = useState<"ask" | "repairing" | "done">("ask");
  const [results, setResults] = useState<Result[]>([]);
  const [trashing, setTrashing] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  const originals = results.flatMap((r) => (r.original ? [r.original] : []));
  const busy = step === "repairing" || trashing;
  const files = plural(paths.length, "file");

  async function repair() {
    setStep("repairing");
    for (const path of paths) {
      let result: Result;
      try {
        const { durationS, originalPath } = await repairClip(path);
        result = { path, seconds: durationS, original: originalPath, problem: null };
      } catch (e) {
        result = {
          path,
          seconds: null,
          original: null,
          problem: e instanceof Error ? e.message : String(e),
        };
      }
      setResults((r) => [...r, result]);
    }
    setStep("done");
  }

  async function trashOriginals() {
    setTrashing(true);
    setProblem(null);
    const failed: string[] = [];
    for (const path of originals) {
      try {
        await deleteToTrash(path);
      } catch {
        failed.push(basename(path));
      }
    }
    setTrashing(false);
    if (failed.length === 0) {
      onClose(true);
      return;
    }
    setResults((all) =>
      all.map((r) =>
        r.original && !failed.includes(basename(r.original))
          ? { ...r, original: null }
          : r,
      ),
    );
    setProblem(`Couldn't be moved to the trash: ${failed.join(", ")}`);
  }

  const title =
    step === "ask"
      ? `Attempt to repair ${files}?`
      : step === "repairing"
        ? `Repairing ${Math.min(results.length + 1, paths.length)} of ${paths.length}…`
        : `Repaired ${results.filter((r) => r.seconds !== null).length} of ${files}`;

  return createPortal(
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
      <div
        role="dialog"
        aria-label={title}
        className="flex max-h-[90vh] w-[32rem] flex-col gap-3 overflow-y-auto rounded-lg border border-neutral-700 bg-neutral-900 p-6 text-sm text-neutral-300"
      >
        <h2 className="font-semibold text-neutral-100">{title}</h2>

        {step === "ask" && (
          <p className="text-xs text-neutral-400">
            The camera was interrupted before it finished writing{" "}
            {paths.length === 1 ? "this clip" : "these clips"}. The repair makes
            a playable copy of everything up to that point. The unfinished{" "}
            {paths.length === 1 ? "file is" : "files are"} kept until you decide
            what to do with {paths.length === 1 ? "it" : "them"}.
          </p>
        )}

        <ul className="max-h-60 shrink-0 space-y-1 overflow-y-auto rounded-md bg-neutral-950 p-2 text-xs">
          {paths.map((path) => {
            const r = results.find((x) => x.path === path);
            return (
              <li key={path}>
                <div className="flex justify-between gap-3">
                  <span className="truncate font-mono text-neutral-400" title={path}>
                    {basename(path)}
                  </span>
                  {r && r.seconds !== null && (
                    <span className="shrink-0 text-green-400">
                      {r.seconds < 0.1 ? "Under 0.1" : r.seconds.toFixed(1)} s
                      recovered
                    </span>
                  )}
                </div>
                {r?.problem && <div className="text-red-400">{r.problem}</div>}
              </li>
            );
          })}
        </ul>

        {step === "done" && originals.length > 0 && (
          <p className="text-xs text-neutral-400">
            The repaired clips are in your library. If you keep the unfinished
            files, they stay in the same folder with <code>.original</code> added
            to their names, and Trip Viewer ignores them.
          </p>
        )}
        {problem && <p className="text-xs text-red-400">{problem}</p>}

        <div className="flex justify-end gap-2">
          {step !== "done" ? (
            <>
              <button
                onClick={() => onClose(false)}
                disabled={busy}
                className="rounded-md border border-neutral-700 px-3 py-1.5 text-xs font-medium hover:bg-neutral-800 disabled:opacity-50"
              >
                Cancel
              </button>
              <button
                onClick={() => void repair()}
                disabled={busy}
                className="rounded-md bg-sky-700 px-3 py-1.5 text-xs font-medium text-white hover:bg-sky-600 disabled:opacity-50"
              >
                {busy ? "Repairing…" : "Attempt repair"}
              </button>
            </>
          ) : originals.length > 0 ? (
            <>
              <button
                onClick={() => void trashOriginals()}
                disabled={busy}
                className="rounded-md border border-neutral-700 px-3 py-1.5 text-xs font-medium hover:bg-neutral-800 disabled:opacity-50"
              >
                Move unfinished files to the trash
              </button>
              <button
                onClick={() => onClose(true)}
                disabled={busy}
                className="rounded-md bg-sky-700 px-3 py-1.5 text-xs font-medium text-white hover:bg-sky-600 disabled:opacity-50"
              >
                Keep them
              </button>
            </>
          ) : (
            <button
              onClick={() => onClose(results.some((r) => r.seconds !== null))}
              className="rounded-md bg-sky-700 px-3 py-1.5 text-xs font-medium text-white hover:bg-sky-600"
            >
              Close
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
