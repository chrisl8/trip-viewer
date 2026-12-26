import { useEffect, useState } from "react";
import {
  confirmVideoDisplay,
  getVideoDisplay,
  restartForVideoDisplay,
} from "../../ipc/videoDisplay";

const SECONDS = 20;

/**
 * Asks whether the window can be seen after a video display change, and
 * undoes the change if nobody answers. A bad setting can blank the whole
 * window, so silence has to mean "no".
 */
export function VideoDisplayTrial() {
  const [secondsLeft, setSecondsLeft] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getVideoDisplay()
      .then((info) => {
        if (info?.launch === "trial") setSecondsLeft(SECONDS);
      })
      .catch((e) => console.error("getVideoDisplay failed", e));
  }, []);

  useEffect(() => {
    if (secondsLeft === null || error) return;
    if (secondsLeft === 0) {
      undo();
      return;
    }
    const timer = setTimeout(() => setSecondsLeft(secondsLeft - 1), 1000);
    return () => clearTimeout(timer);
  }, [secondsLeft, error]);

  function undo() {
    restartForVideoDisplay().catch((e) => setError(String(e)));
  }

  function keep() {
    confirmVideoDisplay()
      .then(() => setSecondsLeft(null))
      .catch((e) => setError(String(e)));
  }

  if (secondsLeft === null) return null;

  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-black/70">
      <div
        role="alertdialog"
        aria-labelledby="video-trial-title"
        className="w-[28rem] rounded-md border border-neutral-700 bg-neutral-900 p-5 text-neutral-100"
      >
        <h2 id="video-trial-title" className="text-base font-semibold">
          Can you see this window properly?
        </h2>
        <p className="mt-2 text-sm text-neutral-300">
          You changed how video is displayed. This only checks that the window
          works. You can still change it back in Settings after trying a video.
        </p>
        {error ? (
          <p className="mt-3 rounded-md bg-red-950 px-3 py-2 text-xs text-red-300">
            {error}. Unless you keep it, the change will be undone the next time
            you start Trip Viewer.
          </p>
        ) : (
          <p className="mt-3 text-xs text-neutral-400">
            Undoing the change and restarting in {secondsLeft}{" "}
            {secondsLeft === 1 ? "second" : "seconds"}.
          </p>
        )}
        <div className="mt-5 flex justify-end gap-2">
          <button
            onClick={undo}
            className="rounded-md border border-neutral-700 px-3 py-1 text-sm text-neutral-300 hover:bg-neutral-800"
          >
            Undo now
          </button>
          {/* Not focused on purpose: a stray key press at a blank window
              must not keep the setting that blanked it. */}
          <button
            onClick={keep}
            className="rounded-md bg-sky-700 px-3 py-1 text-sm text-white hover:bg-sky-600"
          >
            Yes, keep it
          </button>
        </div>
      </div>
    </div>
  );
}
