import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { type AviOriginal, remakeAviVideo } from "../../ipc/library";
import { scanFolder } from "../../ipc/scanner";
import { useStore } from "../../state/store";
import { plural } from "../../utils/tripSummary";

interface Props {
  avis: AviOriginal[];
  onClose: () => void;
}

/** Makes the videos again that v0.9.1 cut off at a damaged spot. An old video
 *  is only replaced once the new one is finished and checked. */
export function RemakeVideosDialog({ avis, onClose }: Props) {
  // Fixed at open, so the list doesn't change while videos are made.
  const [todo] = useState(avis);
  const [done, setDone] = useState<number | null>(null);
  const [result, setResult] = useState<string | null>(null);
  const [failed, setFailed] = useState<{ name: string; reason: string }[]>([]);
  const [logPath, setLogPath] = useState<string | null>(null);
  const stop = useRef(false);
  const made = useRef(0);
  const busy = done !== null && result === null;
  const short = todo.filter((a) => a.tooShort).length;
  const without = todo.length - short;

  function close() {
    onClose();
    // The new videos are longer, which can also join trips.
    const { currentArchive, setStatus, setScanResult, setMainView, setError } =
      useStore.getState();
    if (made.current === 0 || !currentArchive) return;
    setStatus("loading");
    scanFolder(currentArchive.root)
      .then((scan) => {
        setScanResult(scan);
        // It opens the player; stay here.
        setMainView("manage");
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !busy) close();
    }
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  });

  async function run() {
    const failures: typeof failed = [];
    setDone(0);
    for (const [i, avi] of todo.entries()) {
      if (stop.current) break;
      try {
        const report = await remakeAviVideo(avi.name);
        if (report.outcome === "made") made.current++;
        if (report.reason) failures.push({ name: avi.name, reason: report.reason });
        if (report.logPath) setLogPath(report.logPath);
      } catch (e) {
        failures.push({
          name: avi.name,
          reason: e instanceof Error ? e.message : String(e),
        });
      }
      setDone(i + 1);
    }
    setFailed(failures);
    setResult(
      [
        `${plural(made.current, "video")} made.`,
        stop.current && "You stopped before the rest.",
        failures.length > 0 &&
          `${plural(failures.length, "AVI file")} couldn't be made into a video. Each one is listed below with the reason, and is still in "AVI originals".`,
        made.current > 0 &&
          "If you already made timelapses of these trips, rebuild them in the Timelapse tab.",
      ]
        .filter(Boolean)
        .join(" "),
    );
  }

  const title = short > 0 ? "Make videos again?" : "Make missing videos?";
  return createPortal(
    <div
      className="fixed inset-0 z-40 flex items-center justify-center bg-black/60"
      onClick={() => !busy && close()}
    >
      <div
        role="dialog"
        aria-label={title}
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[90vh] w-[30rem] flex-col gap-3 overflow-y-auto rounded-md border border-neutral-700 bg-neutral-900 p-4 text-sm text-neutral-300"
      >
        <h2 className="text-base font-semibold text-neutral-100">{title}</h2>
        {short > 0 && (
          <p>
            Trip Viewer makes {plural(short, "video")} again from the AVI files,
            with everything that can be saved. Each old video is replaced only
            after its new one is finished and checked.
          </p>
        )}
        {without > 0 && (
          <p>
            {short > 0 ? "It also tries" : "Trip Viewer tries"}{" "}
            {plural(without, "AVI file")} that {without === 1 ? "has" : "have"}{" "}
            no video yet. If one can&apos;t be made, you&apos;ll see why.
          </p>
        )}
        <p className="text-xs text-neutral-500">
          Your AVI files don&apos;t change. Damaged recordings can still be
          shorter than they were in the car.
        </p>
        {result && (
          <p className="rounded-md bg-neutral-800 px-2 py-2 text-xs text-neutral-200">
            {result}
          </p>
        )}
        {failed.length > 0 && (
          <ul
            aria-label="AVI files without a new video"
            className="max-h-48 shrink-0 select-text overflow-y-auto rounded-md bg-neutral-800 px-2 py-2 text-xs"
          >
            {failed.map((f) => (
              <li key={f.name} className="mb-2 last:mb-0">
                <div className="break-all text-neutral-200">{f.name}</div>
                <div className="text-neutral-400">{f.reason}</div>
              </li>
            ))}
          </ul>
        )}
        {result && logPath && (
          <p className="select-text break-all text-xs text-neutral-500">
            Log: {logPath}
          </p>
        )}
        <div className="flex items-center justify-end gap-2">
          {busy && (
            <span className="mr-auto text-xs text-neutral-400">
              {done} of {todo.length} done
            </span>
          )}
          <button
            onClick={() => {
              if (busy) stop.current = true;
              else close();
            }}
            className="rounded-md border border-neutral-700 px-3 py-1 text-neutral-300 hover:bg-neutral-800"
          >
            {busy ? "Stop" : result ? "Close" : "Cancel"}
          </button>
          {!result && (
            <button
              onClick={() => void run()}
              disabled={busy}
              className="rounded-md bg-blue-600 px-3 py-1 text-white hover:bg-blue-500 disabled:cursor-not-allowed disabled:bg-neutral-700"
            >
              {busy ? "Making videos…" : "Make videos"}
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
