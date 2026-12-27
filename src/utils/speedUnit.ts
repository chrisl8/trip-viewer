export type SpeedUnit = "kmh" | "mph";

const UNITS: Record<SpeedUnit, { perMps: number; label: string }> = {
  kmh: { perMps: 3.6, label: "km/h" },
  mph: { perMps: 2.23694, label: "mph" },
};

/** A speed as a whole number in the given unit, and the unit's name. */
export function speedInUnit(mps: number, unit: SpeedUnit) {
  const { perMps, label } = UNITS[unit];
  return { value: Math.round(mps * perMps), label };
}
