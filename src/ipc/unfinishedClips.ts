import { invoke } from "@tauri-apps/api/core";

export async function getTrashUnfinishedClips(): Promise<boolean> {
  return invoke("get_trash_unfinished_clips");
}

export async function setTrashUnfinishedClips(enabled: boolean): Promise<void> {
  return invoke("set_trash_unfinished_clips", { enabled });
}
