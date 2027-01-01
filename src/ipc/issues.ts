import { invoke } from "@tauri-apps/api/core";

/** Move a single file to the OS recycle bin / Trash. */
export function deleteToTrash(path: string): Promise<void> {
  return invoke("issues_delete_to_trash", { path });
}

export interface RepairedClip {
  durationS: number;
  /** Where the unfinished file is now. */
  originalPath: string;
}

/** Make an interrupted clip playable. The unfinished file is kept. */
export function repairClip(path: string): Promise<RepairedClip> {
  return invoke("repair_clip", { path });
}

/** Drop the library's record of clips whose files are all gone. */
export function forgetDeletedSegments(segmentIds: string[]): Promise<number> {
  return invoke("issues_forget_deleted_segments", { segmentIds });
}
