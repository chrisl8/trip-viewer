import { describe, expect, it } from "vitest";
import type { CameraKind, Segment, Trip } from "../types/model";
import {
  availableRecordingModes,
  countTripsWithoutMode,
  filterTripsByRecordingMode,
  segmentMode,
  tripModes,
} from "./recordingMode";

// Only the fields used by recording-mode filtering are needed in these fixtures.
function segment(cameraKind: CameraKind, filePath: string, isEvent = false): Segment {
  return {
    cameraKind,
    isEvent,
    channels: [{ filePath }],
  } as Segment;
}

function trip(id: string, ...segments: Segment[]): Trip {
  return { id, segments } as Trip;
}

describe("segmentMode", () => {
  it("distinguishes 70mai normal, event, parking and time-lapse recordings", () => {
    expect(segmentMode(segment("mai70", "/Videos/NO20260529-120000-000001F.MP4"))).toBe("normal");
    expect(segmentMode(segment("mai70", "/Videos/EV20260529-120100-000002F.MP4", true))).toBe("event");
    // Windows paths and renamed import copies retain the same mode.
    expect(segmentMode(segment("mai70", "C:\\Videos\\PA20260529-120200-000003B_1.MP4"))).toBe("parking");
    expect(segmentMode(segment("mai70", "/Videos/LA20260529-120300-000004C.MOV"))).toBe("lapse");
  });

  it("recognizes VIOFO and GM parking recordings while keeping events as events", () => {
    expect(segmentMode(segment("viofo", "/Videos/2023_0821_180010_062PF.MP4"))).toBe("parking");
    expect(segmentMode(segment("viofo", "/Videos/2023_0821_180010_PR_1.MP4"))).toBe("parking");
    expect(segmentMode(segment("viofo", "/Videos/2025_0706_201953_F.MP4"))).toBe("normal");
    expect(segmentMode(segment("viofo", "/Videos/RO/2023_0821_180010_062PF.MP4", true))).toBe("event");

    expect(segmentMode(segment("gm", "/Videos/00001_20250603T140000_FR_SECY_NP.mp4"))).toBe("parking");
    expect(segmentMode(segment("gm", "/Videos/00002_20250603T140500_FR_THFT_PR.mp4", true))).toBe("event");
    expect(segmentMode(segment("gm", "/Videos/00003_20250603T141000_FR_NRML_NP.mp4"))).toBe("normal");
  });

  it.each<CameraKind>(["wolfBox", "thinkware", "miltona", "generic"])(
    "uses the existing event flag for %s",
    (camera) => {
      expect(segmentMode(segment(camera, "/Videos/normal.MP4"))).toBe("normal");
      expect(segmentMode(segment(camera, "/Videos/event.MP4", true))).toBe("event");
      // A parent directory or another camera's filename doesn't imply a 70mai mode.
      expect(segmentMode(segment(camera, "/PA20260529-120200-000003F.MP4/normal.MP4"))).toBe("normal");
      expect(segmentMode(segment(camera, "/Videos/PA20260529-120200-000003F.MP4"))).toBe("normal");
    },
  );

  it("handles deleted segments without inventing a normal recording", () => {
    const deleted = { ...segment("mai70", ""), channels: [], isTombstone: true };
    expect(segmentMode(deleted)).toBeNull();
    expect(segmentMode({ ...deleted, isEvent: true })).toBe("event");
  });
});

describe("trip recording-mode filtering", () => {
  const normal = trip("normal", segment("mai70", "NO20260529-120000-000001F.MP4"));
  const parking = trip("parking", segment("mai70", "PA20260529-120100-000002F.MP4"));
  const mixed = trip(
    "mixed",
    segment("mai70", "NO20260529-120200-000003F.MP4"),
    segment("mai70", "EV20260529-120300-000004F.MP4", true),
    segment("mai70", "LA20260529-120400-000005F.MP4"),
  );
  const archived = trip("archived");
  const trips = [normal, parking, mixed, archived];

  it("offers only available modes in a stable order", () => {
    expect(availableRecordingModes([mixed, parking, normal])).toEqual([
      "normal", "event", "parking", "lapse",
    ]);
    expect(availableRecordingModes([normal])).toEqual(["normal"]);
    expect(availableRecordingModes([])).toEqual([]);
    expect([...tripModes(mixed)]).toEqual(["normal", "event", "lapse"]);
  });

  it("counts the trips that only have timelapses left", () => {
    const deleted = { ...segment("mai70", ""), channels: [], isTombstone: true };
    expect(countTripsWithoutMode(trips)).toBe(1);
    expect(countTripsWithoutMode([archived, trip("deleted", deleted), normal])).toBe(2);
    // A deleted event is still known to be an event, so a filter can show it.
    expect(countTripsWithoutMode([trip("event", { ...deleted, isEvent: true })])).toBe(0);
  });

  it("defaults to all trips and preserves order for each filter", () => {
    expect(filterTripsByRecordingMode(trips, "all")).toBe(trips);
    expect(filterTripsByRecordingMode(trips, "normal").map((t) => t.id)).toEqual(["normal", "mixed"]);
    expect(filterTripsByRecordingMode(trips, "event")).toEqual([mixed]);
    expect(filterTripsByRecordingMode(trips, "parking")).toEqual([parking]);
    expect(filterTripsByRecordingMode(trips, "lapse")).toEqual([mixed]);
    expect(filterTripsByRecordingMode([normal], "parking")).toEqual([]);
    // Filtering returns whole trips without removing other segments.
    expect(filterTripsByRecordingMode(trips, "event")[0].segments).toHaveLength(3);
  });
});
