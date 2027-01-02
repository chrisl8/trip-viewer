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
  /** An older version made that MP4 and probably left a part out. */
  tooShort: boolean;
}

export function listAviOriginals(): Promise<AviOriginal[]> {
  return invoke<AviOriginal[]>("list_avi_originals");
}

/** False if the file stayed because no working video holds all of it. */
export function removeAviOriginal(name: string): Promise<boolean> {
  return invoke<boolean>("remove_avi_original", { name });
}

/** A camera's small copy of a video, which older versions imported too. */
export interface CameraPreview {
  path: string;
  sizeBytes: number;
  /** The full video it is a copy of. Null if that is gone. */
  video: string | null;
}

export function listCameraPreviews(): Promise<CameraPreview[]> {
  return invoke<CameraPreview[]>("list_camera_previews");
}

export interface RemovedPreviews {
  removed: number;
  failures: { path: string; message: string }[];
}

/** Trashes every preview whose full video is in the library. */
export function removeCameraPreviews(): Promise<RemovedPreviews> {
  return invoke<RemovedPreviews>("remove_camera_previews");
}

export interface RemakeReport {
  outcome: "made" | "notNeeded" | "unusable" | "failed";
  /** Why there is no new video, if there should be one. */
  reason: string | null;
  logPath: string | null;
}

/** Make the MP4 of one AVI again, or for the first time. */
export function remakeAviVideo(
  name: string,
): Promise<RemakeReport> {
  return invoke("remake_avi_video", { name });
}
