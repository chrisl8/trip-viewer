import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { oneFileWindow } from "../utils/oneFileWindow";

const IS_LINUX =
  typeof navigator !== "undefined" && navigator.userAgent.includes("Linux");

/** The dialog plugin's windows can end up behind the app on Linux. See
 *  `file_window.rs`. */
function chooseOnLinux(
  choose: "folder" | "file" | "saveMp4",
  title: string,
  suggestedName?: string,
): Promise<string | null> {
  return invoke<string | null>("choose_path", { choose, title, suggestedName });
}

// All of these resolve null if the user cancels.

export function pickFolder(
  title: string = "Select a folder of dashcam footage",
): Promise<string | null> {
  return oneFileWindow(() =>
    IS_LINUX
      ? chooseOnLinux("folder", title)
      : open({ directory: true, multiple: false, title }),
  );
}

export function pickProgram(title: string): Promise<string | null> {
  const isWindows = navigator.userAgent.toLowerCase().includes("windows");
  return oneFileWindow(() =>
    IS_LINUX
      ? chooseOnLinux("file", title)
      : open({
          multiple: false,
          directory: false,
          title,
          // Programs have no extension elsewhere.
          filters: isWindows
            ? [{ name: "Executable", extensions: ["exe"] }]
            : undefined,
        }),
  );
}

export function pickMp4ToSave(
  title: string,
  suggestedName: string,
): Promise<string | null> {
  return oneFileWindow(() =>
    IS_LINUX
      ? chooseOnLinux("saveMp4", title, suggestedName)
      : save({
          title,
          defaultPath: suggestedName,
          filters: [{ name: "MP4 video", extensions: ["mp4"] }],
        }),
  );
}
