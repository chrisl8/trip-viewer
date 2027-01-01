import {
  CSSProperties,
  MutableRefObject,
  useEffect,
  useLayoutEffect,
  useState,
} from "react";
import clsx from "clsx";
import type { Segment } from "../../types/model";
import { ChannelPanel } from "./ChannelPanel";
import { useStore } from "../../state/store";
import { videoSrcFor } from "../../utils/videoSrc";
import {
  hasSurroundView,
  SURROUND_CELLS,
  SURROUND_GAP,
  surroundSizes,
} from "./surroundLayout";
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
 * the full column width. Works for 1, 2, 3, 4+ channels. A surround-view
 * camera starts in its own layout instead (see `surroundLayout.ts`).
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
  const [grid, setGrid] = useState<HTMLDivElement | null>(null);

  const surroundView = useStore((s) => s.surroundView);
  const setSurroundView = useStore((s) => s.setSurroundView);
  const surround = surroundView && hasSurroundView(channels.map((c) => c.label));
  const [gridSize, setGridSize] = useState({ width: 0, height: 0 });
  useLayoutEffect(() => {
    if (!grid || !surround) return;
    const measure = () =>
      setGridSize({ width: grid.clientWidth, height: grid.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(grid);
    return () => observer.disconnect();
  }, [grid, surround]);

  function toggleFullscreen(all: boolean) {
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
    const panel = channelRefs.current.get(effectivePrimary ?? "")?.parentElement;
    void (all ? grid : panel)?.requestFullscreen();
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
  const sizes = surroundSizes(gridSize.width, gridSize.height);
  const gridTemplate: CSSProperties = surround
    ? {
        gridTemplateColumns: `${sizes.mirror}px ${sizes.middle}px ${sizes.mirror}px`,
        gridTemplateRows: `${sizes.row}px ${sizes.row}px`,
        gap: SURROUND_GAP,
        placeContent: "center",
      }
    : { gridTemplateRows: `repeat(${rowCount}, minmax(0, 1fr))` };

  return (
    <div
      ref={setGrid}
      className={clsx(
        "col-span-2 grid min-h-0 min-w-0 grid-cols-[2fr_1fr] gap-2",
        windowFullscreen.active && allCameras && "fixed inset-0 z-[1100] bg-black",
      )}
      style={gridTemplate}
    >
      {channels.map((channel) => {
        const isPrimary = channel.label === effectivePrimary;
        const idx = isPrimary
          ? 0
          : secondaries.findIndex((c) => c.label === channel.label);
        const cell = surround ? SURROUND_CELLS[channel.label] : undefined;

        return (
          <div
            key={channel.label}
            style={
              cell
                ? { gridColumn: cell.column, gridRow: cell.row }
                : gridStyle(isPrimary, idx, secondaries.length, rowCount)
            }
          >
            <ChannelPanel
              ref={setRef(channel.label)}
              label={channel.label}
              src={videoSrcFor(channel.filePath, videoPort)}
              positioning={positioning}
              isMaster={isPrimary}
              turned={
                cell?.turn && {
                  degrees: cell.turn,
                  width: sizes.mirrorHeight,
                  height: sizes.mirror,
                }
              }
              fillWindow={isPrimary && windowFullscreen.active && !allCameras}
              onClick={
                isPrimary && !surround
                  ? undefined
                  : () => {
                      setPrimaryChannel(channel.label);
                      if (surround) setSurroundView(false);
                    }
              }
              onDoubleClick={
                isPrimary && !surround ? () => toggleFullscreen(false) : undefined
              }
            />
          </div>
        );
      })}
    </div>
  );
}
