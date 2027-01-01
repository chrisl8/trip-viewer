import {
  type CSSProperties,
  forwardRef,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import clsx from "clsx";
import { usePausedZoom } from "./usePausedZoom";
import { useStore } from "../../state/store";
import { holdFrame } from "../../utils/heldFrame";
import { loadVideo, releaseVideo, restoreVideo } from "../../utils/videoLifecycle";

// Diagnostic toggles. Both default off so production builds stay silent.
//
//   DEBUG_MEDIA          — once-per-second summary per channel: media time,
//                          real-time ratio, readyState, buffered window, and
//                          event counts since the last tick. Also logs a
//                          "boundary" line whenever the src changes. Low-volume
//                          and enough to characterise stutter vs. boundary
//                          stalls without drowning the console.
//   DEBUG_MEDIA_VERBOSE  — per-event stream (~20 events/sec during stutter on
//                          WebKitGTK). Turn on only for short captures when
//                          you need event ordering.
const DEBUG_MEDIA = false;
const DEBUG_MEDIA_VERBOSE = false;

const MEDIA_EVENTS = [
  "loadstart",
  "loadedmetadata",
  "loadeddata",
  "canplay",
  "canplaythrough",
  "waiting",
  "stalled",
  "suspend",
  "emptied",
  "abort",
  "play",
  "playing",
  "pause",
  "seeking",
  "seeked",
  "ended",
  "error",
] as const;

interface Props {
  label: string;
  src: string;
  isMaster: boolean;
  positioning?: boolean;
  /** Cover the whole app window (Linux fullscreen, see useWindowFullscreen). */
  fillWindow?: boolean;
  /** Show the picture turned. The size is the panel's, before turning. */
  turned?: { degrees: -90 | 90; width: number; height: number };
  onClick?: () => void;
  onDoubleClick?: () => void;
}

export const ChannelPanel = forwardRef<HTMLVideoElement, Props>(
  function ChannelPanel({ label, src, isMaster, positioning = false, fillWindow = false, turned, onClick, onDoubleClick }, ref) {
    const [error, setError] = useState<string | null>(null);
    const [ready, setReady] = useState(false);
    // True while this channel is in a coverage gap (camera was off for
    // this stretch in tiered playback). The SyncEngine holds the
    // `<video>`; we paint black over it. Always false in Original mode.
    const gapped = useStore((s) => s.gappedChannels[label] ?? false);
    // `showLoading` is `!ready` debounced by LOADING_OVERLAY_DELAY_MS.
    // Fast loads (the common case on Windows/Chromium and on macOS now
    // that the loopback HTTP server feeds AVFoundation moov immediately)
    // complete before this flips true, so the user sees a smooth cut
    // from one segment's last frame to the next segment's first frame
    // without a flash of "Loading…". Genuinely slow loads still show it.
    const [showLoading, setShowLoading] = useState(false);
    const localRef = useRef<HTMLVideoElement | null>(null);
    // The last picture of the previous clip covers the <video> until the new
    // one has a picture, which takes up to about a second. Without it every
    // camera goes black at each clip change.
    const heldRef = useRef<HTMLCanvasElement | null>(null);
    const [holding, setHolding] = useState(false);
    const tripId = useStore((s) => s.loadedTripId);
    const heldTripRef = useRef(tripId);

    // Merge the forwarded ref with our local ref so we can attach debug
    // listeners without disturbing whatever the parent is doing with the ref.
    const setRefs = useCallback(
      (node: HTMLVideoElement | null) => {
        localRef.current = node;
        if (typeof ref === "function") ref(node);
        else if (ref) ref.current = node;
      },
      [ref],
    );

    // Free the decoder on unmount (leaving the Player tab, or a channel
    // disappearing). Deliberately not keyed on `src`: swapping `src` on a
    // live element already replaces its pipeline without leaking.
    const srcRef = useRef(src);
    srcRef.current = src;
    useLayoutEffect(() => {
      const video = localRef.current;
      if (!video) return;
      restoreVideo(video, srcRef.current);
      return () => releaseVideo(video);
    }, []);

    const isPlaying = useStore((s) => s.isPlaying);
    const canZoom = !isPlaying && ready && !error && !gapped;
    const zoom = usePausedZoom(localRef, canZoom, src, turned !== undefined);

    // `src` is set here instead of in the JSX, because React would replace it
    // before the old picture can be copied. Another trip's picture is never
    // held, so nobody mistakes it for the trip they just picked.
    useLayoutEffect(() => {
      const video = localRef.current;
      const sameTrip = heldTripRef.current === tripId;
      heldTripRef.current = tripId;
      if (!video || video.getAttribute("src") === src) return;
      // If the last clip never got to show its picture, keep the older one.
      setHolding(
        sameTrip &&
          (holding ||
            (!gapped && !!heldRef.current && holdFrame(video, heldRef.current))),
      );
      loadVideo(video, src);
      setError(null);
      setReady(false);
      // Only a new `src` changes what the panel shows.
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [src]);

    // Two frames later the new picture has been painted.
    useEffect(() => {
      if (!holding) return;
      if (error) {
        setHolding(false);
        return;
      }
      if (!ready || positioning) return;
      let frame = requestAnimationFrame(() => {
        frame = requestAnimationFrame(() => setHolding(false));
      });
      return () => cancelAnimationFrame(frame);
    }, [holding, ready, positioning, error]);

    useEffect(() => {
      if (DEBUG_MEDIA) {
        console.log(`[media/${label}] boundary src=…${src.slice(-50)}`);
      }
    }, [src, label]);

    // Keep only the selected camera audible without changing the app volume
    // remembered by PipeWire/WirePlumber across streams.
    useEffect(() => {
      const video = localRef.current;
      if (!video) return;
      video.defaultMuted = !isMaster;
      video.muted = !isMaster;
    }, [isMaster, src]);

    // The loading overlay covers the <video> until `loadeddata` fires,
    // so the user sees "Loading…" rather than the black <video> element
    // while the decoder is preparing the first frame.
    useEffect(() => {
      const video = localRef.current;
      if (!video) return;

      const onLoaded = () => setReady(true);
      video.addEventListener("loadeddata", onLoaded);
      if (video.readyState >= 2) setReady(true);

      return () => {
        video.removeEventListener("loadeddata", onLoaded);
      };
    }, [src]);

    // Debounce the overlay. If `ready` flips back to true within the
    // delay window (almost always, on a healthy machine), the timer is
    // cleared and the overlay never paints.
    useEffect(() => {
      if (ready) {
        setShowLoading(false);
        return;
      }
      const LOADING_OVERLAY_DELAY_MS = holding ? 2000 : 150;
      const t = window.setTimeout(() => setShowLoading(true), LOADING_OVERLAY_DELAY_MS);
      return () => window.clearTimeout(t);
    }, [ready, holding]);

    useEffect(() => {
      if (!DEBUG_MEDIA && !DEBUG_MEDIA_VERBOSE) return;
      const video = localRef.current;
      if (!video) return;

      const mountedAt = performance.now();
      const counts = new Map<string, number>();

      // Verbose per-event stream.
      const verboseHandler = (ev: Event) => {
        const dt = ((performance.now() - mountedAt) / 1000).toFixed(3);
        const v = ev.currentTarget as HTMLVideoElement;
        const tail = (v.currentSrc || v.src).slice(-50);
        const base =
          `[media/${label}] +${dt}s ${ev.type} ` +
          `rs=${v.readyState} ns=${v.networkState} ` +
          `t=${(v.currentTime).toFixed(3)} paused=${v.paused} ended=${v.ended} ` +
          `…${tail}`;
        if (ev.type === "error") {
          const err = v.error;
          console.error(`${base} code=${err?.code ?? "?"} msg=${err?.message ?? ""}`);
        } else {
          console.log(base);
        }
      };

      // Always-on counter (cheap).
      const countHandler = (ev: Event) => {
        counts.set(ev.type, (counts.get(ev.type) ?? 0) + 1);
      };

      for (const name of MEDIA_EVENTS) {
        if (DEBUG_MEDIA_VERBOSE) video.addEventListener(name, verboseHandler);
        if (DEBUG_MEDIA) video.addEventListener(name, countHandler);
      }

      // Summary tick every 1 s.
      let timer: number | null = null;
      if (DEBUG_MEDIA) {
        let lastWall = performance.now();
        let lastMedia = video.currentTime;
        timer = window.setInterval(() => {
          const nowWall = performance.now();
          const nowMedia = video.currentTime;
          const dWall = (nowWall - lastWall) / 1000;
          const dMedia = nowMedia - lastMedia;
          const rt = dWall > 0 ? ((dMedia / dWall) * 100).toFixed(0) : "—";
          const uptime = ((nowWall - mountedAt) / 1000).toFixed(1);

          // Buffered window end (how far ahead of currentTime is decoded data).
          let bufEnd = "—";
          let bufHead = "—";
          try {
            const b = video.buffered;
            if (b.length > 0) {
              const end = b.end(b.length - 1);
              bufEnd = end.toFixed(2);
              bufHead = (end - nowMedia).toFixed(2);
            }
          } catch {
            // some engines throw on buffered access with no data
          }

          const evSummary =
            counts.size === 0
              ? "events: (none)"
              : "events: " +
                Array.from(counts.entries())
                  .sort((a, b) => b[1] - a[1])
                  .map(([k, v]) => `${k}=${v}`)
                  .join(" ");

          console.log(
            `[media/${label}] +${uptime}s t=${nowMedia.toFixed(2)} ` +
              `Δt=${dMedia.toFixed(2)} rt=${rt}% ` +
              `rs=${video.readyState} ns=${video.networkState} ` +
              `buf=${bufEnd} ahead=${bufHead}s ${evSummary}`,
          );

          counts.clear();
          lastWall = nowWall;
          lastMedia = nowMedia;
        }, 1000);
      }

      return () => {
        if (timer !== null) window.clearInterval(timer);
        for (const name of MEDIA_EVENTS) {
          if (DEBUG_MEDIA_VERBOSE) video.removeEventListener(name, verboseHandler);
          if (DEBUG_MEDIA) video.removeEventListener(name, countHandler);
        }
      };
    }, [label]);

    const turnedBox: CSSProperties | undefined = turned && {
      position: "absolute",
      left: "50%",
      top: "50%",
      maxWidth: "none",
      width: turned.width,
      height: turned.height,
    };

    return (
      <div
        onPointerDownCapture={zoom.onPointerDownCapture}
        onClickCapture={zoom.onClickCapture}
        onClick={onClick}
        onDoubleClick={onDoubleClick}
        className={clsx(
          "group h-full w-full overflow-hidden bg-black",
          fillWindow
            ? "fixed inset-0 z-[1100]"
            : "relative rounded-md [&:fullscreen]:rounded-none",
          (onClick || onDoubleClick) && "cursor-pointer",
        )}
      >
        <video
          ref={setRefs}
          onPointerDown={zoom.onPointerDown}
          onPointerMove={zoom.onPointerMove}
          onPointerUp={zoom.onPointerUp}
          onPointerCancel={zoom.onPointerCancel}
          onLostPointerCapture={zoom.onLostPointerCapture}
          style={{
            // Turned first and moved last, so zooming and dragging follow the
            // screen.
            transform:
              [
                turned && "translate(-50%, -50%)",
                zoom.view.scale > 1 &&
                  `translate(${zoom.view.x}px, ${zoom.view.y}px) scale(${zoom.view.scale})`,
                turned && `rotate(${turned.degrees}deg)`,
              ]
                .filter(Boolean)
                .join(" ") || undefined,
            ...turnedBox,
            touchAction: canZoom && zoom.view.scale > 1 ? "none" : "auto",
            cursor: canZoom && zoom.view.scale > 1 ? "grab" : undefined,
          }}
          className={clsx("h-full w-full object-contain", positioning && "invisible")}
          muted={!isMaster}
          preload="auto"
          playsInline
          onError={(e) => {
            const video = e.currentTarget as HTMLVideoElement;
            const code = video.error?.code ?? 0;
            const message = video.error?.message ?? "";
            const networkState = video.networkState;
            // Dump everything the browser knows so the terminal/devtools
            // console can disambiguate "couldn't load" from "couldn't decode".
            console.error(
              `[${label}] video error code=${code} networkState=${networkState} ` +
                `src=${video.currentSrc || video.src} message=${message}`,
            );
            const map: Record<number, string> = {
              1: "aborted",
              2: "network error (failed to load)",
              3: "decode error",
              4: "source not supported (load or codec failure)",
            };
            setError(map[code] ?? `playback error ${code}`);
          }}
        />

        <canvas
          ref={heldRef}
          aria-hidden
          className={clsx(
            "pointer-events-none absolute inset-0 h-full w-full bg-black object-contain",
            !holding && "hidden",
          )}
          style={{
            ...turnedBox,
            transform: turned && `translate(-50%, -50%) rotate(${turned.degrees}deg)`,
          }}
        />

        {canZoom && (
          <div
            // Top right: dashcams burn the time and speed in along the bottom.
            className={clsx(
              "absolute right-2 top-2 z-20 flex items-center gap-1 rounded bg-black/80 p-1 text-xs text-white transition-opacity group-hover:opacity-100",
              zoom.view.scale <= 1 && "opacity-0",
            )}
            // Don't take keyboard focus, or Space would press the button
            // again as well as starting playback.
            onMouseDown={(event) => event.preventDefault()}
            onClick={(event) => event.stopPropagation()}
            onDoubleClick={(event) => event.stopPropagation()}
          >
            <button
              type="button"
              aria-label={`Zoom out ${label}`}
              disabled={zoom.view.scale <= 1}
              className="rounded px-2 py-1 hover:bg-neutral-700 disabled:opacity-40"
              onClick={() => zoom.changeZoom(1 / 1.5)}
            >
              −
            </button>
            <button
              type="button"
              aria-label={`Reset zoom ${label}`}
              title="Reset zoom and pan"
              className="rounded px-2 py-1 hover:bg-neutral-700"
              onClick={zoom.reset}
            >
              {Math.round(zoom.view.scale * 100)}%
            </button>
            <button
              type="button"
              aria-label={`Zoom in ${label}`}
              disabled={zoom.view.scale >= 8}
              className="rounded px-2 py-1 hover:bg-neutral-700 disabled:opacity-40"
              onClick={() => zoom.changeZoom(1.5)}
            >
              +
            </button>
          </div>
        )}
        {gapped && (
          <div className="absolute inset-0 flex items-center justify-center bg-black text-xs text-neutral-600">
            camera off
          </div>
        )}

        <div
          className={clsx(
            "absolute left-2 top-2 flex-col items-start gap-1 group-[:fullscreen]:hidden",
            fillWindow ? "hidden" : "flex",
          )}
        >
          <div
            className={clsx(
              "rounded px-2 py-1 text-xs font-medium uppercase tracking-wide backdrop-blur",
              isMaster ? "bg-blue-500/80 text-white" : "bg-black/60 text-neutral-200",
            )}
          >
            {label}
          </div>
          {onClick && (
            <div className="rounded bg-black/60 px-2 py-0.5 text-[10px] text-neutral-300 opacity-0 backdrop-blur transition-opacity group-hover:opacity-100">
              Click to enlarge
            </div>
          )}
          {onDoubleClick && (
            <div className="rounded bg-black/60 px-2 py-0.5 text-[10px] text-neutral-300 opacity-0 backdrop-blur transition-opacity group-hover:opacity-100">
              Double-click for fullscreen
            </div>
          )}
          {canZoom && (
            <div className="rounded bg-black/60 px-2 py-0.5 text-[10px] text-neutral-300 opacity-0 backdrop-blur transition-opacity group-hover:opacity-100">
              {zoom.view.scale > 1 ? "Drag to move" : "Scroll to zoom"}
            </div>
          )}
        </div>

        {showLoading && !error && (
          <div className="absolute inset-0 flex items-center justify-center bg-black text-xs text-neutral-500">
            Loading…
          </div>
        )}

        {error && (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-1 bg-red-950/80 p-4 text-center">
            <div className="text-xs font-semibold uppercase tracking-wide text-red-300">
              {label}
            </div>
            <div className="text-xs text-red-200">{error}</div>
          </div>
        )}
      </div>
    );
  },
);
