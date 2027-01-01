import { useEffect, useRef } from "react";
import type { MutableRefObject } from "react";
import { useStore } from "../state/store";
import { addSample, logPlayback, type ChannelSample } from "./playbackLog";
import type { SyncEngine } from "./SyncEngine";

const SAMPLE_MS = 1000;
/** Seeks and loads quicker than this aren't worth a line. */
const SLOW_MS = 300;

/** Watches the cameras for the playback log. It only listens and reads, and
 *  must never change playback. */
export function usePlaybackRecorder(
  channelRefs: MutableRefObject<Map<string, HTMLVideoElement | null>>,
  labels: string[],
  segmentId: string | null,
  /** What was loaded, without anything that identifies the trip. */
  description: string,
  engine: SyncEngine | null,
): void {
  const labelsKey = labels.join("|");
  // Cameras that jumped since the last sample, which says nothing about how
  // well they play. The seek itself is in the log.
  const jumped = useRef(new Set<string>());

  useEffect(() => {
    if (!segmentId) return;
    logPlayback(description);
    const cleanups: (() => void)[] = [];
    for (const label of labels) {
      const video = channelRefs.current.get(label);
      if (!video) continue;
      const loadStart = performance.now();
      let seekStart: number | null = null;
      const on = (name: string, handler: () => void) => {
        video.addEventListener(name, handler);
        cleanups.push(() => video.removeEventListener(name, handler));
      };
      on("loadeddata", () => {
        logPlayback(
          `${label} loaded in ${Math.round(performance.now() - loadStart)} ms, ` +
            `${video.videoWidth}x${video.videoHeight}`,
        );
      });
      on("seeking", () => {
        jumped.current.add(label);
        seekStart ??= performance.now();
      });
      on("seeked", () => {
        const took = seekStart === null ? 0 : performance.now() - seekStart;
        seekStart = null;
        if (took >= SLOW_MS) logPlayback(`${label} took ${Math.round(took)} ms to seek`);
      });
      on("waiting", () => logPlayback(`${label} is waiting for video`));
      on("ended", () => logPlayback(`${label} reached its end`));
      // Only the code: the message can hold the file's address.
      on("error", () => logPlayback(`${label} failed, media error ${video.error?.code ?? "?"}`));
    }
    return () => cleanups.forEach((fn) => fn());
    // The description is only wanted as it was when this clip was loaded.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [segmentId, labelsKey, channelRefs]);

  useEffect(() => {
    if (!engine) return;
    interface Reading {
      time: number;
      frames: number | null;
      dropped: number | null;
    }
    const read = (video: HTMLVideoElement): Reading => {
      const quality = video.getVideoPlaybackQuality?.();
      return {
        time: video.currentTime,
        // Zero from the start means the web engine doesn't count.
        frames: quality?.totalVideoFrames || null,
        dropped: quality ? quality.droppedVideoFrames : null,
      };
    };
    let last = new Map<string, Reading>();
    let lastAt = 0;

    const timer = window.setInterval(() => {
      const { isPlaying, gappedChannels } = useStore.getState();
      // Timers are slowed down in a hidden window, which would look like a hang.
      if (!isPlaying || document.hidden) {
        last = new Map();
        return;
      }
      const at = performance.now();
      const interval = (at - lastAt) / 1000;
      const drifts = engine.drifts();
      const now = new Map<string, Reading>();
      const channels: ChannelSample[] = [];
      for (const label of labels) {
        const video = channelRefs.current.get(label);
        if (!video) continue;
        const reading = read(video);
        now.set(label, reading);
        const before = last.get(label);
        if (!before || video.seeking || jumped.current.has(label)) continue;
        const since = (a: number | null, b: number | null) =>
          a === null || b === null ? null : Math.max(0, a - b);
        channels.push({
          label,
          time: reading.time,
          moved: reading.time - before.time,
          expected: interval * video.playbackRate,
          drift: drifts.get(label) ?? null,
          still: gappedChannels[label] ? "no footage here" : video.ended ? "ended" : null,
          frames: since(reading.frames, before.frames),
          dropped: since(reading.dropped, before.dropped),
        });
      }
      if (channels.length) addSample({ at, interval, channels });
      jumped.current.clear();
      last = now;
      lastAt = at;
    }, SAMPLE_MS);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [engine, labelsKey, channelRefs]);
}
