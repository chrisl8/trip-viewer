import { useEffect, useRef, useState } from "react";
import { formatPlaybackLog } from "../../engine/playbackLog";
import { getSystemDetails } from "../../ipc/playbackDetails";
import { getVideoDisplay } from "../../ipc/videoDisplay";
import { useStore } from "../../state/store";
import { buildPlaybackDetails, describeVideoDisplay } from "../../utils/playbackDetails";

/** WebKit on Linux hides the graphics card's name, and creating a WebGL context
 *  there can crash with some drivers. The backend reads it from the system. */
function webglRenderer(): string | null {
  if (navigator.userAgent.includes("Linux")) return null;
  const gl = document.createElement("canvas").getContext("webgl");
  if (!gl) return null;
  const info = gl.getExtension("WEBGL_debug_renderer_info");
  const name = info ? String(gl.getParameter(info.UNMASKED_RENDERER_WEBGL)) : null;
  gl.getExtension("WEBGL_lose_context")?.loseContext();
  return name;
}

export function PlaybackDetails() {
  // Read ahead, because WebKit only allows copying directly in the click.
  const [system, setSystem] = useState<[string, string][] | null>(null);
  const [text, setText] = useState<string | null>(null);
  const [status, setStatus] = useState("");
  const areaRef = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    let gone = false;
    void Promise.allSettled([getSystemDetails(), getVideoDisplay()]).then(
      ([details, display]) => {
        if (gone) return;
        const lines: [string, string][] =
          details.status === "fulfilled" ? details.value : [["Computer", "couldn't be read"]];
        if (display.status === "fulfilled" && display.value) {
          lines.push(["Video display", describeVideoDisplay(display.value)]);
        }
        setSystem(lines);
      },
    );
    return () => {
      gone = true;
    };
  }, []);

  function copy() {
    if (!system) return;
    const { importStatus, scanRunning, timelapseRunning } = useStore.getState();
    const running = [
      importStatus === "running" && "import",
      scanRunning && "scan",
      timelapseRunning && "timelapse",
    ].filter(Boolean);
    const gpu = webglRenderer();
    const details = buildPlaybackDetails(
      [
        ...system,
        ...(gpu ? [["Graphics", gpu] as [string, string]] : []),
        ["Running now", running.join(", ") || "nothing else"],
      ],
      formatPlaybackLog(),
    );
    setText(details);
    setStatus("");
    navigator.clipboard.writeText(details).then(
      () => setStatus("Copied. This is the text:"),
      () => {
        setStatus("Couldn't copy it. Select the text and copy it yourself:");
        areaRef.current?.select();
      },
    );
  }

  return (
    <section className="mt-8 max-w-2xl">
      <h2 className="text-base font-semibold">Playback problems</h2>
      <p className="mt-1 text-sm text-neutral-400">
        If videos stutter, freeze or drift apart, copy these details soon after
        it happens and paste them into your report. They cover about the last 10
        minutes of playback since the app started, and describe your computer
        and video format. They don&apos;t include file names, dates, places or
        GPS positions, and nothing is sent unless you paste it somewhere.
      </p>
      <button
        type="button"
        onClick={copy}
        disabled={!system}
        className="mt-3 rounded-md bg-sky-700 px-3 py-1 text-sm text-white hover:bg-sky-600 disabled:opacity-50"
      >
        Copy playback details
      </button>
      {text !== null && (
        <>
          <p role="status" className="mt-3 text-sm text-neutral-300">
            {status}
          </p>
          <textarea
            ref={areaRef}
            readOnly
            aria-label="Playback details"
            value={text}
            className="mt-2 h-72 w-full resize-y rounded-md border border-neutral-800 bg-neutral-900 p-2 font-mono text-xs text-neutral-300"
          />
        </>
      )}
    </section>
  );
}
