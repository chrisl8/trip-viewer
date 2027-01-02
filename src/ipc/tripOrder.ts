import { invoke } from "@tauri-apps/api/core";

export function getNewestTripsFirst(): Promise<boolean> {
  return invoke("get_newest_trips_first");
}

export function setNewestTripsFirst(newestFirst: boolean): Promise<void> {
  return invoke("set_newest_trips_first", { newestFirst });
}
