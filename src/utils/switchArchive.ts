import { openArchive, type CurrentArchive } from "../ipc/archive";
import { useStore } from "../state/store";

/** Open the picked folder as the archive, with the splash up from the first
 *  moment: on a slow drive this can take a while. It stays up during `scan`. */
export async function switchArchive(
  folder: string,
  scan?: (info: CurrentArchive) => Promise<void>,
): Promise<CurrentArchive> {
  const name = folder.split(/[\\/]/).filter(Boolean).pop() ?? folder;
  useStore.setState({ archiveSwitch: { name, phase: "opening" } });
  try {
    const info = await openArchive(folder);
    if (scan) {
      useStore.setState({ archiveSwitch: { name, phase: "scanning" } });
    }
    useStore.getState().setCurrentArchive(info);
    await scan?.(info);
    return info;
  } finally {
    useStore.setState({ archiveSwitch: null });
  }
}
