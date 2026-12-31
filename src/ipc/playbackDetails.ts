import { invoke } from "@tauri-apps/api/core";

/** `[name, value]` pairs about this computer, for a bug report. */
export function getSystemDetails(): Promise<[string, string][]> {
  return invoke("get_system_details");
}
