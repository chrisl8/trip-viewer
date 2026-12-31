/** What playback did recently, kept in memory for "Copy playback details" in
 *  Settings. People paste it into public bug reports, so never pass file names,
 *  paths, places, dates or GPS positions to anything here.
 *
 *  Only events and one sample a second are kept, so it costs next to nothing
 *  and is always on. */

/** One sample a second while playing, so this is the last 10 minutes. */
const MAX_SAMPLES = 600;
const MAX_EVENTS = 500;
/** The same event again this soon is counted instead of listed. */
const MERGE_MS = 1000;
/** The two writers of the playback time normally differ by a frame or two. */
const CLOCK_BACK_S = 0.1;
/** Drift that is worth showing. The engine corrects 0.5 s and up on Linux. */
const ODD_DRIFT_S = 0.3;
/** GitHub refuses comments over 65,536 characters. */
const MAX_LOG_CHARS = 50_000;

interface LogEvent {
  at: number;
  lastAt: number;
  key: string;
  text: string;
  count: number;
}

export interface ChannelSample {
  label: string;
  /** Position in the camera's own file, in seconds. */
  time: number;
  /** Seconds it moved since the last sample, and how many it should have. */
  moved: number;
  expected: number;
  /** Seconds ahead of where the first camera says it should be. */
  drift: number | null;
  /** Why it isn't expected to move, or null. */
  still: "ended" | "no footage here" | null;
  /** Null where the web engine doesn't count them. */
  frames: number | null;
  dropped: number | null;
}

export interface Sample {
  at: number;
  /** Seconds since the last sample. Far over 1 means the app itself hung. */
  interval: number;
  channels: ChannelSample[];
}

let events: LogEvent[] = [];
let samples: Sample[] = [];
let clock: { time: number; source: string } | null = null;

export function logPlayback(text: string, key: string = text): void {
  const at = performance.now();
  const last = events[events.length - 1];
  if (last && last.key === key && at - last.lastAt < MERGE_MS) {
    last.count += 1;
    last.lastAt = at;
    last.text = text;
    return;
  }
  events.push({ at, lastAt: at, key, text, count: 1 });
  if (events.length > MAX_EVENTS) events.shift();
}

export function addSample(sample: Sample): void {
  samples.push(sample);
  if (samples.length > MAX_SAMPLES) samples.shift();
}

/** Call for every write of the shared playback time, to catch it going back
 *  without anyone seeking. The map marker follows that time. */
export function noteClock(time: number, source: string): void {
  if (clock && time < clock.time - CLOCK_BACK_S) {
    logPlayback(
      `Playback time went back ${(clock.time - time).toFixed(2)} s, ` +
        `from ${clock.time.toFixed(2)} (${clock.source}) to ${time.toFixed(2)} (${source})`,
      "clock",
    );
  }
  clock = { time, source };
}

/** After a seek or a new clip the time may go back. */
export function resetClock(): void {
  clock = null;
}

export function clearPlaybackLog(): void {
  events = [];
  samples = [];
  clock = null;
}

function isOdd(c: ChannelSample): boolean {
  if (c.still) return false;
  if (c.drift !== null && Math.abs(c.drift) > ODD_DRIFT_S) return true;
  if (c.moved < c.expected * 0.5 || c.moved > c.expected * 1.5) return true;
  // The position can move on while the picture is frozen.
  return c.frames === 0;
}

function describeChannel(c: ChannelSample): string {
  const at = `${c.label} ${c.time.toFixed(2)}`;
  if (c.still) return `${at} (${c.still})`;
  if (!isOdd(c)) return at;
  const notes = [`moved ${c.moved.toFixed(2)} of ${c.expected.toFixed(2)} s`];
  if (c.drift !== null) {
    notes.push(`${c.drift < 0 ? "" : "+"}${Math.round(c.drift * 1000)} ms off`);
  }
  if (c.frames !== null) notes.push(`${c.frames} frames`);
  if (c.dropped) notes.push(`${c.dropped} dropped`);
  return `${at} (${notes.join(", ")})`;
}

function stamp(ms: number): string {
  const s = Math.floor(ms / 1000);
  return `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
}

function describeQuietRun(run: Sample[]): string {
  const drifts = run.flatMap((s) =>
    s.channels.flatMap((c) => (c.still || c.drift === null ? [] : [Math.abs(c.drift)])),
  );
  const dropped = run.reduce(
    (sum, s) => sum + s.channels.reduce((n, c) => n + (c.dropped ?? 0), 0),
    0,
  );
  const from = stamp(run[0].at);
  const to = stamp(run[run.length - 1].at);
  return (
    `${from === to ? from : `${from}-${to}`} Playing normally` +
    (drifts.length ? `, cameras within ${Math.round(Math.max(...drifts) * 1000)} ms` : "") +
    (dropped ? `, ${dropped} frames dropped` : "")
  );
}

/** The log as text, oldest first. Seconds in which nothing was wrong are
 *  combined into one line, so the odd ones stand out. */
export function formatPlaybackLog(maxChars = MAX_LOG_CHARS): string {
  const entries: ({ at: number } & ({ event: LogEvent } | { sample: Sample }))[] = [
    ...events.map((event) => ({ at: event.at, event })),
    ...samples.map((sample) => ({ at: sample.at, sample })),
  ].sort((a, b) => a.at - b.at);

  const lines: string[] = [];
  let quiet: Sample[] = [];
  const flush = () => {
    if (quiet.length) lines.push(describeQuietRun(quiet));
    quiet = [];
  };
  for (const entry of entries) {
    if ("sample" in entry) {
      const { sample } = entry;
      const hung = sample.interval > 1.5;
      if (!hung && !sample.channels.some(isOdd)) {
        quiet.push(sample);
        continue;
      }
      flush();
      lines.push(
        `${stamp(sample.at)} ` +
          (hung ? `App was busy for ${sample.interval.toFixed(1)} s. ` : "") +
          sample.channels.map(describeChannel).join(" | "),
      );
    } else {
      flush();
      const { event } = entry;
      lines.push(
        `${stamp(event.at)} ${event.text}` + (event.count > 1 ? ` (${event.count} times)` : ""),
      );
    }
  }
  flush();
  if (lines.length === 0) return "Nothing has been played since the app started.";

  let size = 0;
  let first = lines.length;
  while (first > 0 && size + lines[first - 1].length + 1 <= maxChars) {
    first -= 1;
    size += lines[first].length + 1;
  }
  const kept = lines.slice(first);
  if (first > 0) kept.unshift(`(${first} older lines left out)`);
  return kept.join("\n");
}
