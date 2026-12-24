import { invoke } from "@tauri-apps/api/core";

export type WindowDrawing = "auto" | "fast" | "compatible";
export type VideoFrames = "auto" | "copy" | "direct";

export interface VideoDisplay {
  windowDrawing: WindowDrawing;
  videoFrames: VideoFrames;
}

export interface VideoDisplayInfo {
  /** `trial`: a new choice is waiting to be confirmed. `reverted`: it
   *  never was, so it got undone. `safe`: started with --safe-video. */
  launch: "normal" | "trial" | "reverted" | "safe";
  saved: VideoDisplay;
  /** What "Automatic" means on this machine. */
  auto: VideoDisplay;
  inUse: VideoDisplay;
  /** `NAME=value` when the user's environment decides instead. */
  drawingOverride: string | null;
  framesOverride: string | null;
  needsRestart: boolean;
}

/** `null` on platforms where these settings don't apply. */
export function getVideoDisplay(): Promise<VideoDisplayInfo | null> {
  return invoke("get_video_display");
}

export function setVideoDisplay(
  choice: VideoDisplay,
): Promise<VideoDisplayInfo | null> {
  return invoke("set_video_display", { choice });
}

export function confirmVideoDisplay(): Promise<void> {
  return invoke("confirm_video_display");
}

/** Restart to apply a change, or to undo one that wasn't confirmed. */
export function restartForVideoDisplay(): Promise<void> {
  return invoke("restart_for_video_display");
}
