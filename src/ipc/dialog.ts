import { open } from "@tauri-apps/plugin-dialog";
import { oneFileWindow } from "../utils/oneFileWindow";

export async function pickFolder(
  title: string = "Select a folder of dashcam footage",
): Promise<string | null> {
  const selected = await oneFileWindow(() =>
    open({
      directory: true,
      multiple: false,
      title,
    }),
  );
  if (typeof selected === "string") return selected;
  return null;
}
