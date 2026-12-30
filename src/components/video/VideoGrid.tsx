import { CSSProperties, MutableRefObject, useEffect, useLayoutEffect, useRef, useState } from "react";
import clsx from "clsx";
import type { Segment } from "../../types/model";
import { ChannelPanel } from "./ChannelPanel";
import { useStore } from "../../state/store";
import { isAviPath, videoSrcFor } from "../../utils/videoSrc";
import { useWindowFullscreen } from "./useWindowFullscreen";

// Both Linux and macOS need the tiny loopback HTTP server
// (src-tauri/src/video_server.rs) for <video> playback, for different
// reasons:
//
//   Linux (WebKitGTK + GStreamer): Tauri's convertFileSrc returns
//     `asset://localhost/...` but WebKitGTK's <video> has no URI handler
//     for the `asset` scheme and fails with FormatError. `file://` URLs
//     are blocked by cross-origin policy between the webview and the
//     filesystem.
//
//   macOS (WKWebView + AVFoundation): the asset:// handler on macOS does
//     not honor HTTP Range requests. Wolfbox MP4s have `moov` at EOF, so
//     without range support AVFoundation linearly buffers ~14 s of mdat
//     before it can start decoding the primary 4K channel.
//
// The Rust server is fully Range-capable (206 Partial Content), so
// whoever has a non-zero videoPort uses HTTP. Windows (WebView2) handles
// the default asset protocol correctly and gets videoPort = 0, falling
// through to convertFileSrc.
const IS_LINUX =
  typeof navigator !== "undefined" &&
  navigator.userAgent.includes("Linux") &&
  !navigator.userAgent.includes("Android");

const IS_MAC =
  typeof navigator !== "undefined" &&
  navigator.userAgent.includes("Mac OS X");

interface Props {
  positioning?: boolean;
  /** Shared map of label → <video> element, populated by callback refs.
   *  Stable identity across renders so useSyncEngine doesn't re-run. */
  channelRefs: MutableRefObject<Map<string, HTMLVideoElement | null>>;
  activeSegment: Segment | null;
  /** Filled in here with a function that shows every camera fullscreen, or
   *  leaves fullscreen. */
  toggleAllFullscreenRef: MutableRefObject<(() => void) | null>;
}

/**
 * Compute CSS grid placement for a channel panel.
 *
 * Layout philosophy: primary takes col 1 full height; secondaries stack
 * in col 2. Row count adapts to secondary count so each secondary gets
 * the full column width. Works for 1, 2, 3, 4+ channels.
 */
function gridStyle(
  isPrimary: boolean,
  secondaryIndex: number,
  secondaryCount: number,
  rowCount: number,
): CSSProperties {
  if (secondaryCount === 0) {
    // Single channel: fill the whole area.
    return { gridColumn: "1 / 3", gridRow: "1 / 3" };
  }
  if (isPrimary) {
    // Primary occupies col 1, spanning all rows. Using rowCount (not
    // secondaryCount) ensures the primary fills the full grid height even
    // when rowCount > secondaryCount (the 2-channel case, where rowCount=2
    // but secondaryCount=1). Without this, an empty grid row captures
    // pointer events from the transport controls below via a Chromium
    // compositor hit-testing edge case.
    return { gridColumn: 1, gridRow: `1 / ${rowCount + 1}` };
  }
  // Secondary cell: col 2, one row per secondary.
  return { gridColumn: 2, gridRow: secondaryIndex + 1 };
}

/** GM Surround Vision: mirrors on the sides, front above rear. */
function surroundStyle(label: string, index: number): CSSProperties {
  switch (label) {
    case "Mirror Left":
      return { gridColumn: 1, gridRow: "1 / 3" };
    case "Front":
      return { gridColumn: 2, gridRow: 1 };
    case "Rear":
      return { gridColumn: 2, gridRow: 2 };
    case "Mirror Right":
      return { gridColumn: 3, gridRow: "1 / 3" };
    default:
      return { gridColumn: 2, gridRow: (index % 2) + 1 };
  }
}

export function VideoGrid({ channelRefs, activeSegment, toggleAllFullscreenRef, positioning = false }: Props) {
  const primaryChannel = useStore((s) => s.primaryChannel);
  const setPrimaryChannel = useStore((s) => s.setPrimaryChannel);
  const videoPort = useStore((s) => s.videoPort);

  // Always use canonical (Rust-sorted) order. The store's `primaryChannel`
  // label just tells us which of the rendered panels gets the primary
  // slot — it doesn't change tree order.
  const channels = activeSegment?.channels ?? [];
  const effectivePrimary =
    channels.find((c) => c.label === primaryChannel)?.label ??
    channels[0]?.label;

  const windowFullscreen = useWindowFullscreen();
  // Linux only: what fills the window, every camera or just the main one.
  const [allCameras, setAllCameras] = useState(false);
  const gridRef = useRef<HTMLDivElement | null>(null);

  const surround = activeSegment?.cameraKind === "gm";
  const gridVisible = !!activeSegment && !((IS_LINUX || IS_MAC) && !videoPort);
  const [surroundSize, setSurroundSize] = useState({ width: 0, height: 0 });

  useLayoutEffect(() => {
    const grid = gridRef.current;
    if (!surround || !gridVisible || !grid) return;
    const update = () => {
      const width = grid.clientWidth;
      const height = grid.clientHeight;
      setSurroundSize((prev) =>
        prev.width === width && prev.height === height ? prev : { width, height },
      );
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(grid);
    return () => observer.disconnect();
  }, [surround, gridVisible]);

  function toggleFullscreen(all: boolean, fullscreenLabel?: string) {
    if (!effectivePrimary) return; // nothing to show
    if (IS_LINUX) {
      setAllCameras(all);
      windowFullscreen.toggle();
      return;
    }
    if (document.fullscreenElement) {
      void document.exitFullscreen();
      return;
    }
    // Fullscreen the panel, not the <video>, so the zoom controls stay
    // available.
    const panel = channelRefs.current.get(fullscreenLabel ?? effectivePrimary ?? "")?.parentElement;
    void (all ? gridRef.current : panel)?.requestFullscreen();
  }

  useEffect(() => {
    toggleAllFullscreenRef.current = () => toggleFullscreen(true);
    return () => {
      toggleAllFullscreenRef.current = null;
    };
  });

  // On first render of a segment (or when primaryChannel is null from a
  // trip/segment change), initialize primary to the first channel in
  // canonical order. This is also the sync master.
  useEffect(() => {
    if (!activeSegment) return;
    const master = activeSegment.channels[0]?.label ?? null;
    if (!master) return;
    // If primaryChannel is stale (references a label no longer in the
    // segment, e.g. after switching from 3-channel Wolf Box to 2-channel
    // Thinkware), reset it.
    const valid = activeSegment.channels.some((c) => c.label === primaryChannel);
    if (!valid) setPrimaryChannel(master);
  }, [activeSegment, primaryChannel, setPrimaryChannel]);

  if ((IS_LINUX || IS_MAC) && !videoPort) {
    return (
      <div className="col-span-2 flex items-center justify-center text-sm text-neutral-500">
        Starting video server…
      </div>
    );
  }

  if (!activeSegment) {
    return (
      <div className="col-span-2 flex items-center justify-center text-sm text-neutral-500">
        Select a trip from the list to begin playback.
      </div>
    );
  }

  const secondaries = channels.filter((c) => c.label !== effectivePrimary);

  function setRef(label: string) {
    return (node: HTMLVideoElement | null) => {
      if (node) {
        channelRefs.current.set(label, node);
      } else {
        channelRefs.current.delete(label);
      }
    };
  }

  // Row template: if primary takes full height and there are N
  // secondaries, we need N rows. Minimum of 2 rows for aesthetic
  // symmetry when there's only 1 secondary.
  const rowCount = Math.max(secondaries.length, 2);
  const gridTemplateRows = `repeat(${rowCount}, minmax(0, 1fr))`;

  // Each half of the center is 16:9; each rotated mirror is 9:16.
  const surroundHeight = Math.min(
    surroundSize.height,
    surroundSize.width / (9 / 16 + 8 / 9 + 9 / 16),
  );
  const surroundGrid: CSSProperties | null = surround
    ? {
        gridTemplateColumns: surroundHeight > 0
          ? [surroundHeight * 9 / 16, surroundHeight * 8 / 9, surroundHeight * 9 / 16]
              .map((n) => String(n) + "px").join(" ")
          : "9fr 16fr 9fr",
        gridTemplateRows: surroundHeight > 0
          ? "repeat(2, " + (surroundHeight / 2) + "px)"
          : "repeat(2, minmax(0, 1fr))",
        justifyContent: "center",
        alignContent: "center",
        gap: 0,
        backgroundColor: "#000",
        minHeight: 0,
        overflow: "hidden",
      }
    : null;

  return (
    <div
      ref={gridRef}
      className={clsx(
        "col-span-2 grid grid-cols-[2fr_1fr] gap-2",
        windowFullscreen.active && allCameras && "fixed inset-0 z-[1100] bg-black",
      )}
      style={surroundGrid ?? { gridTemplateRows }}
    >
      {channels.map((channel) => {
        const isPrimary = channel.label === effectivePrimary;
        const idx = isPrimary
          ? 0
          : secondaries.findIndex((c) => c.label === channel.label);

        return (
          <div
            key={channel.label}
            style={surround
              ? surroundStyle(channel.label, secondaries.indexOf(channel) + 1)
              : gridStyle(isPrimary, idx, secondaries.length, rowCount)}
          >
            <ChannelPanel
              ref={setRef(channel.label)}
              label={channel.label}
              src={videoSrcFor(channel.filePath, videoPort)}
              aviPath={isAviPath(channel.filePath) ? channel.filePath : undefined}
              videoPort={videoPort}
              rotation={surround
                ? channel.label === "Mirror Left" ? -90
                  : channel.label === "Mirror Right" ? 90
                  : 0
                : 0}
              positioning={positioning}
              isMaster={isPrimary}
              fillWindow={isPrimary && windowFullscreen.active && !allCameras}
              onClick={isPrimary || surround ? undefined : () => setPrimaryChannel(channel.label)}
              onDoubleClick={surround
                ? () => {
                    setPrimaryChannel(channel.label);
                    toggleFullscreen(false, channel.label);
                  }
                : isPrimary ? () => toggleFullscreen(false) : undefined}
            />
          </div>
        );
      })}
    </div>
  );
}
