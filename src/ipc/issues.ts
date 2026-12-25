import { invoke } from "@tauri-apps/api/core";

/** Move a single file to the OS recycle bin / Trash. */
export function deleteToTrash(path: string): Promise<void> {
  return invoke("issues_delete_to_trash", { path });
}

/** Drop the library's record of clips whose files are all gone. */
export function forgetDeletedSegments(segmentIds: string[]): Promise<number> {
  return invoke("issues_forget_deleted_segments", { segmentIds });
}
