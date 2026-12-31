import type { Segment, Trip } from "../types/model";
import type { VideoDisplayInfo } from "../ipc/videoDisplay";

/** What the player loaded, for the playback log. People share that, so it
 *  must not say which trip this is: no names, dates or places. */
export function describeSource(
  sourceMode: string,
  trip: Trip | undefined,
  segment: Segment | null,
): string {
  if (!segment) return "Nothing loaded";
  if (sourceMode !== "original") {
    const cameras = segment.channels.map((c) => c.label).join(", ");
    return `Loading ${sourceMode} timelapse from ${segment.cameraKind}: ${cameras}`;
  }
  const index = trip?.segments.findIndex((s) => s.id === segment.id) ?? -1;
  const cameras = segment.channels.map((c) =>
    [
      c.label,
      // The scanner doesn't know the HEVC tag "hvc1", which Wolf Box uses.
      c.codec === "unknown" ? "not H.264, probably HEVC," : c.codec,
      c.width && c.height ? `${c.width}x${c.height}` : null,
      c.fpsNum && c.fpsDen ? `${Math.round((c.fpsNum / c.fpsDen) * 100) / 100} fps` : null,
    ]
      .filter(Boolean)
      .join(" "),
  );
  return (
    `Loading original clip ${index + 1} of ${trip?.segments.length ?? "?"} ` +
    `from ${segment.cameraKind}: ${cameras.join(", ")}`
  );
}

export function describeVideoDisplay(info: VideoDisplayInfo): string {
  return [
    info.drawingOverride ?? `window drawing ${info.inUse.windowDrawing}`,
    info.framesOverride ?? `video frames ${info.inUse.videoFrames}`,
    info.launch === "safe" ? "safe video mode" : null,
  ]
    .filter(Boolean)
    .join(", ");
}

export function buildPlaybackDetails(system: [string, string][], log: string): string {
  return [
    "Trip Viewer playback details",
    "",
    ...system.map(([name, value]) => `${name}: ${value}`),
    "",
    "Recent playback (minutes and seconds since the app started; positions in seconds of video)",
    log,
  ].join("\n");
}
