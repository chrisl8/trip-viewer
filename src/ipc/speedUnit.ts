import { invoke } from "@tauri-apps/api/core";
import type { SpeedUnit } from "../utils/speedUnit";

export interface SpeedUnitInfo {
  saved: SpeedUnit | "auto";
  /** What "Automatic" means on this computer. */
  auto: SpeedUnit;
}

export function getSpeedUnit(): Promise<SpeedUnitInfo> {
  return invoke("get_speed_unit");
}

export function setSpeedUnit(unit: SpeedUnit | "auto"): Promise<void> {
  return invoke("set_speed_unit", { unit });
}
