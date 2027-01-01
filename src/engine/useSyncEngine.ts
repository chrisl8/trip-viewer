import { useEffect, useReducer, useRef, useState } from "react";
import { positionOriginalMedia } from "./positionOriginalMedia";
import { SyncEngine } from "./SyncEngine";
import { useStore } from "../state/store";
import type { CurveSegment } from "../utils/speedCurve";

/**
 * Wire up a `SyncEngine` instance for the current segment.
 *
 * @param channelRefs  Map keyed by channel label; populated by `VideoGrid`
 *                     as each `<video>` element mounts.
 * @param channelLabels Ordered list of labels in the current segment
 *                     (canonical order — first entry is the sync master).
 * @param activeSegmentId The current segment id (changing this recreates the engine).
 * @param channelCurves Per-channel speed curves keyed by label, for tiered
 *                     playback. The master's curve maps file-time → concat-time;
 *                     a slave's curve drives its coverage-gap hold/overlay.
 *                     Empty map in Original mode. Captured at engine
 *                     construction (stable per tier, so not a dep).
 * @param originalSeek Reads or consumes the queued seek for a new original segment.
 */
export function useSyncEngine(
  channelRefs: React.MutableRefObject<Map<string, HTMLVideoElement | null>>,
  channelLabels: string[],
  activeSegmentId: string | null,
  channelCurves: Map<string, CurveSegment[]> = new Map(),
  originalSeek?: (segmentId: string, consume?: boolean) => number | null,
): SyncEngine | null {
  const [engine, setEngine] = useState<SyncEngine | null>(null);
  const engineRef = useRef<SyncEngine | null>(null);
  const [, rerender] = useReducer((n: number) => n + 1, 0);

  // Stable string key that captures the identity of the current segment's
  // channel lineup. If either the segment id OR the set of channel labels
  // changes, we tear down the engine and rebuild with the new lineup.
  const labelsKey = channelLabels.join("|");

  useEffect(() => {
    engineRef.current?.pause();
    engineRef.current?.dispose();
    engineRef.current = null;
    setEngine(null);

    if (!activeSegmentId || channelLabels.length === 0) return;

    const masterLabel = channelLabels[0];
    const slaveLabels = channelLabels.slice(1);

    const getEl = (label: string) => channelRefs.current.get(label) ?? null;

    const positions = new Map<HTMLVideoElement, number>();
    const tryInit = () => {
      if (engineRef.current) return;
      const target = originalSeek?.(activeSegmentId) ?? null;
      if (target !== null) {
        let positioned = true;
        for (const label of channelLabels) {
          const video = getEl(label);
          if (!video || !positionOriginalMedia(video, target, positions)) positioned = false;
        }
        if (!positioned) return;
      }
      const master = getEl(masterLabel);
      if (target !== null && master?.error) {
        // Nothing can play without the master. End the seek anyway, so the
        // caller re-renders and shows the cameras that did load.
        originalSeek?.(activeSegmentId, true);
        rerender();
      }
      if (!master || master.readyState < 2) return;

      // Wait for every slave to be ready — if we init with a partial set,
      // the engineRef guard prevents re-initialization and the missing
      // slaves are permanently excluded from control (observable as those
      // channels freezing after scrubbing). A channel that failed to load
      // never gets ready, so leave it out and play the others.
      const slaves: HTMLVideoElement[] = [];
      const includedLabels: string[] = [];
      for (const label of slaveLabels) {
        const el = getEl(label);
        if (el?.error) continue;
        if (!el || el.readyState < 2) return;
        slaves.push(el);
        includedLabels.push(label);
      }

      const masterCurve = channelCurves.get(masterLabel) ?? null;
      const slaveCurves = includedLabels.map((l) => channelCurves.get(l) ?? null);
      const e = new SyncEngine(master, slaves, includedLabels, masterCurve, slaveCurves, masterLabel);
      if (target !== null) {
        originalSeek?.(activeSegmentId, true);
        useStore.getState().setCurrentTime(master.currentTime);
      }
      e.start();
      engineRef.current = e;
      setEngine(e);
    };

    tryInit();

    // Metadata can arrive before the first frame; seek there first. Wait
    // until the last channel has data and has finished seeking, or failed.
    const allLabels = [masterLabel, ...slaveLabels];
    const listeners: Array<[HTMLVideoElement, () => void]> = [];
    for (const label of allLabels) {
      const el = getEl(label);
      if (!el) continue;
      const h = () => tryInit();
      el.addEventListener("loadedmetadata", h);
      el.addEventListener("seeked", h);
      el.addEventListener("loadeddata", h);
      el.addEventListener("error", h);
      listeners.push([el, h]);
    }

    return () => {
      for (const [el, h] of listeners) {
        el.removeEventListener("loadedmetadata", h);
        el.removeEventListener("seeked", h);
        el.removeEventListener("loadeddata", h);
        el.removeEventListener("error", h);
      }
      engineRef.current?.pause();
      engineRef.current?.dispose();
      engineRef.current = null;
      setEngine(null);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSegmentId, labelsKey, channelRefs, originalSeek]);

  return engine;
}
