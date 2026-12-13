import { useMemo } from "react";
import { Polyline } from "react-leaflet";
import type { CameraKind, GpsPoint } from "../../types/model";
import { routeRunsForCamera } from "./routeContinuity";

interface Props {
  points: GpsPoint[];
  cameraKind: CameraKind;
}

export function TrackPolyline({ points, cameraKind }: Props) {
  const runs = useMemo(
    () => routeRunsForCamera(points, cameraKind).filter((run) => run.length >= 2),
    [points, cameraKind],
  );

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
