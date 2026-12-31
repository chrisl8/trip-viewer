import { invoke } from "@tauri-apps/api/core";

export interface LibraryStorageSummary {
  totalBytes: number;
  originalsBytes: number;
  timelapseBytes: number;
  aviBytes: number;
  reclaimableBytes: number;
  reclaimableTripIds: string[];
}

export function getLibraryStorageSummary(): Promise<LibraryStorageSummary> {
  return invoke<LibraryStorageSummary>("get_library_storage_summary");
}

/** An untouched AVI file, kept next to the MP4 that an import made of it. */
export interface AviOriginal {
  name: string;
  sizeBytes: number;
  /** File name of that MP4. Null if the library doesn't have it. */
  video: string | null;
}

export function listAviOriginals(): Promise<AviOriginal[]> {
  return invoke<AviOriginal[]>("list_avi_originals");
}

/** False if the file stayed because no working video was made from it. */
export function removeAviOriginal(name: string): Promise<boolean> {
  return invoke<boolean>("remove_avi_original", { name });
}
