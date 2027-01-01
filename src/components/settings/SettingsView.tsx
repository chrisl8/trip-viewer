import { useEffect, useState } from "react";
import clsx from "clsx";
import {
  getVideoDisplay,
  restartForVideoDisplay,
  setVideoDisplay,
  type VideoDisplay,
  type VideoDisplayInfo,
} from "../../ipc/videoDisplay";
import {
  getSpeedUnit,
  setSpeedUnit,
  type SpeedUnitInfo,
} from "../../ipc/speedUnit";
import {
  getTrashUnfinishedClips,
  setTrashUnfinishedClips,
} from "../../ipc/unfinishedClips";
import { useStore } from "../../state/store";
import type { SpeedUnit } from "../../utils/speedUnit";
import { PlaybackDetails } from "./PlaybackDetails";

interface Option<T extends string> {
  value: T;
  label: string;
  help: string;
}

const DRAWING_OPTIONS: Option<VideoDisplay["windowDrawing"]>[] = [
  {
    value: "fast",
    label: "Fast",
    help: "Try this if playback is choppy.",
  },
  {
    value: "compatible",
    label: "Compatible",
    help: "Try this if the window is blank or solid grey. It can make high-resolution video choppy.",
  },
];

const FRAME_OPTIONS: Option<VideoDisplay["videoFrames"]>[] = [
  {
    value: "copy",
    label: "Copy each frame",
    help: "Try this if video flickers or old frames flash up.",
  },
  {
    value: "direct",
    label: "Direct",
    help: "Skips the copy, which may help on a slower computer. Switch back if you see flickering.",
  },
];

export function SettingsView() {
  const [info, setInfo] = useState<VideoDisplayInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const importStatus = useStore((s) => s.importStatus);
  const scanRunning = useStore((s) => s.scanRunning);
  const timelapseRunning = useStore((s) => s.timelapseRunning);
  const busy =
    scanRunning ||
    timelapseRunning ||
    importStatus === "running" ||
    importStatus === "paused_unknowns";

  useEffect(() => {
    getVideoDisplay()
      .then(setInfo)
      .catch((e) => setError(String(e)));
  }, []);

  function save(change: Partial<VideoDisplay>) {
    if (!info) return;
    setError(null);
    setVideoDisplay({ ...info.saved, ...change })
      .then(setInfo)
      .catch((e) => setError(String(e)));
  }

  function restart() {
    setError(null);
    restartForVideoDisplay().catch((e) => setError(String(e)));
  }

  return (
    <div className="flex h-full flex-col overflow-hidden bg-neutral-950 text-neutral-100">
      <header className="border-b border-neutral-800 px-4 py-3">
        <h1 className="text-lg font-semibold">Settings</h1>
        <p className="text-xs text-neutral-500">
          These apply to this computer, not to the archive you have open.
        </p>
      </header>

      <div className="flex-1 overflow-auto p-4">
        {error && (
          <div className="mb-4 max-w-2xl rounded-md bg-red-950 px-3 py-2 text-xs text-red-300">
            {error}
          </div>
        )}
        <SpeedUnitSettings onError={setError} />
        <ImportSettings onError={setError} />
        {info && (
          <section className="mt-8 max-w-2xl">
            <h2 className="text-base font-semibold">Video display</h2>
            <p className="mt-1 text-sm text-neutral-400">
              Graphics drivers on Linux differ in what they handle well. Leave
              these on Automatic unless you see one of the problems described
              below. Changes take effect after a restart.
            </p>

            {info.launch === "reverted" && (
              <Notice>
                Your last change was undone because it wasn&apos;t confirmed
                after the restart.
              </Notice>
            )}
            {info.launch === "safe" && (
              <Notice>
                Trip Viewer was started with <code>--safe-video</code>, so it is
                ignoring these settings until you restart it.
              </Notice>
            )}

            <Choice
              title="Window drawing"
              options={DRAWING_OPTIONS}
              saved={info.saved.windowDrawing}
              auto={info.auto.windowDrawing}
              autoReason={
                info.auto.windowDrawing === "compatible"
                  ? "because an NVIDIA driver on X11 can show a blank window otherwise"
                  : null
              }
              override={info.drawingOverride}
              onChange={(windowDrawing) => save({ windowDrawing })}
            />
            <Choice
              title="Video frames"
              options={FRAME_OPTIONS}
              saved={info.saved.videoFrames}
              auto={info.auto.videoFrames}
              autoReason={null}
              override={info.framesOverride}
              onChange={(videoFrames) => save({ videoFrames })}
            />

            {(info.needsRestart || info.launch === "safe") && (
              <div className="mt-5 flex items-center gap-3 rounded-md border border-sky-800 bg-sky-950/50 px-3 py-2">
                <span className="flex-1 text-sm text-sky-100">
                  {busy
                    ? "Restart when the current import, scan or timelapse is finished."
                    : "Restart Trip Viewer to use these settings."}
                </span>
                <button
                  onClick={restart}
                  disabled={busy}
                  className={clsx(
                    "rounded-md px-3 py-1 text-sm",
                    busy
                      ? "cursor-not-allowed bg-neutral-800 text-neutral-500"
                      : "bg-sky-700 text-white hover:bg-sky-600",
                  )}
                >
                  Restart now
                </button>
              </div>
            )}

            <p className="mt-5 text-xs text-neutral-500">
              If a change leaves you with a blank window, wait 20 seconds and it
              undoes itself. If that fails, start Trip Viewer from a terminal
              with <code className="text-neutral-300">--safe-video</code>.
            </p>
          </section>
        )}
        <PlaybackDetails />
      </div>
    </div>
  );
}

const SPEED_OPTIONS: Option<SpeedUnit>[] = [
  { value: "kmh", label: "km/h", help: "Kilometers per hour." },
  { value: "mph", label: "mph", help: "Miles per hour." },
];

function SpeedUnitSettings({
  onError,
}: {
  onError: (message: string | null) => void;
}) {
  const [info, setInfo] = useState<SpeedUnitInfo | null>(null);

  useEffect(() => {
    getSpeedUnit()
      .then(setInfo)
      .catch((e) => onError(String(e)));
  }, [onError]);

  if (!info) return null;
  const { auto } = info;

  function choose(saved: SpeedUnitInfo["saved"]) {
    onError(null);
    setInfo({ saved, auto });
    useStore.setState({ speedUnit: saved === "auto" ? auto : saved });
    setSpeedUnit(saved).catch((e) => onError(String(e)));
  }

  return (
    <section className="max-w-2xl">
      <h2 className="text-base font-semibold">Map</h2>
      <Choice
        title="Speed unit"
        options={SPEED_OPTIONS}
        saved={info.saved}
        auto={auto}
        autoReason="based on its region"
        override={null}
        onChange={choose}
      />
    </section>
  );
}

function ImportSettings({
  onError,
}: {
  onError: (message: string | null) => void;
}) {
  const [enabled, setEnabled] = useState<boolean | null>(null);

  useEffect(() => {
    getTrashUnfinishedClips()
      .then(setEnabled)
      .catch((e) => onError(String(e)));
  }, [onError]);

  if (enabled === null) return null;

  function choose(next: boolean) {
    onError(null);
    setTrashUnfinishedClips(next)
      .then(() => setEnabled(next))
      .catch((e) => onError(String(e)));
  }

  return (
    <section className="mt-8 max-w-2xl">
      <h2 className="text-base font-semibold">Import from SD</h2>
      <label className="mt-3 flex items-start gap-3 rounded-md border border-neutral-800 px-3 py-2 hover:bg-neutral-900">
        <input
          type="checkbox"
          checked={enabled}
          onChange={(e) => choose(e.target.checked)}
          className="mt-1"
        />
        <span>
          <span className="block text-sm">
            Move the unfinished last clip to the trash
          </span>
          <span className="block text-xs text-neutral-400">
            Taking the card out of a Wolf Box while it records leaves a last
            clip that won&apos;t play. This moves it to the trash after an
            import, but only if every camera&apos;s file is unfinished and under
            10 MB. Longer clips and event recordings are kept, because you can
            often repair them in the Issues tab.
          </span>
        </span>
      </label>
    </section>
  );
}

function Notice({ children }: { children: React.ReactNode }) {
  return (
    <div className="mt-3 rounded-md border border-amber-800 bg-amber-950/50 px-3 py-2 text-sm text-amber-200">
      {children}
    </div>
  );
}

function Choice<T extends string>({
  title,
  options,
  saved,
  auto,
  autoReason,
  override,
  onChange,
}: {
  title: string;
  options: Option<T>[];
  saved: T | "auto";
  auto: T;
  autoReason: string | null;
  override: string | null;
  onChange: (value: T | "auto") => void;
}) {
  const autoLabel = options.find((o) => o.value === auto)?.label ?? auto;
  const all: Option<T | "auto">[] = [
    {
      value: "auto",
      label: "Automatic",
      help: `Uses "${autoLabel}" on this computer${autoReason ? `, ${autoReason}` : ""}.`,
    },
    ...options,
  ];
  return (
    <fieldset className="mt-5" disabled={override !== null}>
      <legend className="text-sm font-medium">{title}</legend>
      {override !== null && (
        <Notice>
          <code>{override}</code> is set outside Trip Viewer and decides this
          instead. Remove it from your shell or login settings, then log in
          again to choose here.
        </Notice>
      )}
      <div
        className={clsx(
          "mt-2 flex flex-col gap-1",
          override !== null && "opacity-50",
        )}
      >
        {all.map((o) => (
          <label
            key={o.value}
            className={clsx(
              "flex items-start gap-3 rounded-md border px-3 py-2",
              saved === o.value
                ? "border-sky-700 bg-neutral-900"
                : "border-neutral-800 hover:bg-neutral-900",
            )}
          >
            <input
              type="radio"
              name={title}
              checked={saved === o.value}
              onChange={() => onChange(o.value)}
              className="mt-1"
            />
            <span>
              <span className="block text-sm">{o.label}</span>
              <span className="block text-xs text-neutral-400">{o.help}</span>
            </span>
          </label>
        ))}
      </div>
    </fieldset>
  );
}
