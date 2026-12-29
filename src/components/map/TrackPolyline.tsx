import { useMemo } from "react";
import { Polyline, useMapEvents } from "react-leaflet";
import type { CameraKind, GpsPoint } from "../../types/model";
import { routeRunsForCamera } from "./routeContinuity";
import { routeSeekTime } from "./routeSeek";
import { useStore } from "../../state/store";
import { computeTripTime } from "../../utils/tripTime";

interface Props {
  points: GpsPoint[];
  cameraKind: CameraKind;
  onSeekTripTime: (time: number) => void;
}

export function TrackPolyline({ points, cameraKind, onSeekTripTime }: Props) {
  const runs = useMemo(
    () => routeRunsForCamera(points, cameraKind).filter((run) => run.length >= 2),
    [points, cameraKind],
  );

  const map = useMapEvents({
    click(event) {
      const { trips, loadedTripId, activeSegmentId, currentTime, sourceMode, activeSpeedCurve } =
        useStore.getState();
      const trip = trips.find((trip) => trip.id === loadedTripId);
      const tripTime = computeTripTime(trip, activeSegmentId, currentTime, sourceMode, activeSpeedCurve);
      const target = routeSeekTime(
        runs,
        event.layerPoint,
        (point) => map.latLngToLayerPoint([point.lat, point.lon]),
        tripTime,
      );
      if (target !== null) onSeekTripTime(target);
    },
  });

  if (runs.length === 0) return null;

  return (
    <>
      {runs.map((run, index) => (
        <Polyline
          key={index}
          positions={run.map((p) => [p.lat, p.lon] as [number, number])}
          pathOptions={{ color: "#3b82f6", weight: 3, opacity: 0.7 }}
        />
      ))}
    </>
  );
}
