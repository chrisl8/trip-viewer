import type { CameraKind, Segment, Trip } from "../types/model";

// These are modes the camera recorded in, not the app's generated timelapse archives.
export type RecordingMode = "normal" | "event" | "parking" | "lapse";
export type RecordingModeFilter = RecordingMode | "all";

export const MODE_ORDER: readonly RecordingMode[] = ["normal", "event", "parking", "lapse"];

export const MODE_LABELS: Record<RecordingModeFilter, string> = {
  all: "All",
  normal: "Normal",
  event: "Event",
  parking: "Parking",
  lapse: "Time-lapse",
};

/** Read the mode from an original filename, preserving events marked by the backend. */
function filenameMode(path: string, camera: CameraKind): RecordingMode | null {
  // Library paths can use either Windows or POSIX separators.
  const name = path.split(/[\\/]/).pop() ?? "";

  if (camera === "mai70") {
    // The backend currently scans 70mai parking and time-lapse prefixes as
    // normal. Read the prefixes here so existing libraries need no rescan.
    const match = /^(EV|PA|LA)\d{8}-\d{6}-\d+[FRBC](?:_\d+)?\.(mp4|mov)$/i.exec(name);
    if (match) {
      switch (match[1].toUpperCase()) {
        case "EV":
          return "event";
        case "PA":
          return "parking";
        case "LA":
          return "lapse";
      }
    }
  } else if (camera === "viofo") {
    // VIOFO puts "P" before the channel letter for parking recordings.
    if (/^\d{4}_\d{4}_\d{6}_\d*[Pp][FIRfir](?:_\d+)?\.mp4$/i.test(name)) {
      return "parking";
    }
  } else if (camera === "gm") {
    // GM security and theft recordings use the SECY and THFT mode fields.
    const parts = name.split("_");
    if (parts.length >= 5 && (parts[3] === "SECY" || parts[3] === "THFT")) {
      return "parking";
    }
  }
  return null;
}

/** Classify a segment without changing stored metadata or the backend scanner. */
export function segmentMode(segment: Segment): RecordingMode | null {
  // Keep the filter consistent with the event counts already shown in the sidebar.
  if (segment.isEvent) return "event";

  // Deleted originals lose their filenames, so don't invent a recording mode.
  if (segment.isTombstone && segment.channels.length === 0) return null;

  // Examine all available channels in case the first channel is unavailable.
  for (const channel of segment.channels) {
    const mode = filenameMode(channel.filePath, segment.cameraKind);
    if (mode) return mode;
  }
  // Other cameras expose only the existing event/normal distinction.
  return "normal";
}

/** A trip may contain several recording modes and appears under each of them. */
export function tripModes(trip: Trip): Set<RecordingMode> {
  const modes = new Set<RecordingMode>();
  for (const segment of trip.segments) {
    const mode = segmentMode(segment);
    if (mode) modes.add(mode);
  }
  return modes;
}

/**
 * Trips that no mode can match: only their timelapses are left, and the
 * filenames that said how they were recorded are gone.
 */
export function countTripsWithoutMode(trips: readonly Trip[]): number {
  return trips.filter((trip) => tripModes(trip).size === 0).length;
}

/** Offer only modes that exist in the current library, in a stable order. */
export function availableRecordingModes(trips: readonly Trip[]): RecordingMode[] {
  const modes = new Set<RecordingMode>();
  for (const trip of trips) {
    for (const mode of tripModes(trip)) modes.add(mode);
  }
  return MODE_ORDER.filter((mode) => modes.has(mode));
}

/** Preserve library order and return whole trips; opening a trip still plays all of it. */
export function filterTripsByRecordingMode(trips: Trip[], filter: RecordingModeFilter): Trip[] {
  if (filter === "all") return trips;
  return trips.filter((trip) => tripModes(trip).has(filter));
}
