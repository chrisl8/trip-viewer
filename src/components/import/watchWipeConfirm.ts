import type { UnlistenFn } from "@tauri-apps/api/event";
import { onImportComplete, onWipeConfirm, pendingWipeConfirm } from "../../ipc/importer";
import type { WipeConfirmRequest } from "../../types/import";

// Keep subscription handling separate from rendering so the event/recovery
// order can be tested in the repository's non-DOM Vitest environment.
export function watchWipeConfirm(
  onChange: (prompt: WipeConfirmRequest | null) => void,
): () => void {
  let disposed = false;
  let revision = 0;

  function show(prompt: WipeConfirmRequest | null) {
    // Ignore late events after unmounting, including StrictMode's first mount.
    if (disposed) return;
    revision += 1;
    onChange(prompt);
  }

  const listeners: Promise<UnlistenFn>[] = [
    onWipeConfirm((prompt) => show(prompt)),
    // A finished or cancelled import can no longer wait for a deletion confirmation.
    onImportComplete(() => show(null)),
  ];

  void Promise.all(listeners)
    .then(async () => {
      if (disposed) return;
      const before = revision;
      // Subscribe before reading pending state so no event is lost in between.
      const pending = await pendingWipeConfirm();
      // A newer event takes precedence over the snapshot returned by the query.
      if (!disposed && revision === before) onChange(pending);
    })
    .catch((e: unknown) => {
      console.error("Couldn't load the SD card deletion confirmation:", e);
    });

  return () => {
    disposed = true;
    // Clean up even if registration completes after the component unmounts.
    for (const listener of listeners) {
      void listener.then((unlisten) => unlisten()).catch(() => {});
    }
  };
}
