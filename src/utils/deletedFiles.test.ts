import { describe, expect, it } from "vitest";
import type { Segment, Trip } from "../types/model";
import { dropDeletedFiles } from "./deletedFiles";

function seg(id: string, durationS: number): Segment {
  return {
    id,
    startTime: "2026-10-23T14:21:00",
    durationS,
    isEvent: false,
    channels: ["F", "I", "R"].map((label) => ({
      label,
      filePath: `/v/${id}_${label}.MP4`,
      width: null,
      height: null,
      fpsNum: null,
      fpsDen: null,
      codec: null,
      hasGpmdTrack: false,
    })),
    cameraKind: "wolfBox",
    gpsSupported: true,
    sizeBytes: null,
  };
}

const trip: Trip = {
  id: "t",
  startTime: "2026-10-23T14:21:00",
  endTime: "2026-10-23T14:27:00",
  segments: [seg("a", 180), seg("cut", 0)],
  cameraKind: "wolfBox",
  gpsSupported: true,
};
const cut = ["/v/cut_F.MP4", "/v/cut_I.MP4", "/v/cut_R.MP4"];

describe("dropDeletedFiles", () => {
  it("reports a clip whose files are all gone", () => {
    const r = dropDeletedFiles([trip], cut);
    expect(r.emptied).toEqual([{ tripId: "t", segmentIds: ["cut"] }]);
  });

  it("keeps the other cameras, until files deleted one by one are all gone", () => {
    let trips = [trip];
    for (const path of cut.slice(0, 2)) {
      const r = dropDeletedFiles(trips, [path]);
      expect(r.emptied).toEqual([]);
      trips = r.trips;
    }
    expect(trips[0].segments[1].channels.map((c) => c.label)).toEqual(["R"]);
    expect(trips[0].segments[0]).toBe(trip.segments[0]);
    expect(dropDeletedFiles(trips, [cut[2]]).emptied).toEqual([
      { tripId: "t", segmentIds: ["cut"] },
    ]);
  });

  it("leaves trips alone when the file isn't in one", () => {
    const r = dropDeletedFiles([trip], ["/v/stray.MP4"]);
    expect(r.trips[0]).toBe(trip);
    expect(r.emptied).toEqual([]);
  });
});
