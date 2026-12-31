import { useEffect, useState } from "react";
import { useStore } from "../../state/store";
import { pickFolder } from "../../ipc/dialog";
import { switchArchive } from "../../utils/switchArchive";
import {
  startImport,
  onImportPhase,
  onImportProgress,
  onImportWarning,
  onImportUnknowns,
  onImportComplete,
} from "../../ipc/importer";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { formatBytes } from "../../utils/format";

export function ImportConfirmDialog() {
  const importStatus = useStore((s) => s.importStatus);
  const sources = useStore((s) => s.importSources);
  const setImportStatus = useStore((s) => s.setImportStatus);
  const setImportError = useStore((s) => s.setImportError);
  const resetImport = useStore((s) => s.resetImport);
  // The option applies only to the current import and starts unchecked.
  const [eventsOnly, setEventsOnly] = useState(false);

  useEffect(() => {
    // This component stays mounted while hidden, so reset the choice when
    // the user opens a new import instead of carrying a previous selection over.
    if (importStatus === "confirming") setEventsOnly(false);
  }, [importStatus]);

  // Set up event listeners when import starts
  useEffect(() => {
    if (importStatus !== "running") return;

    const unlisteners: Promise<UnlistenFn>[] = [];

    unlisteners.push(
      onImportPhase((phase) => {
        useStore.getState().setImportPhase(phase);
      }),
    );
    unlisteners.push(
      onImportProgress((progress) => {
        useStore.getState().setImportProgress(progress);
      }),
    );
    unlisteners.push(
      onImportWarning((warning) => {
        useStore.getState().addImportWarning(warning);
      }),
    );
    unlisteners.push(
      onImportUnknowns((unknowns) => {
        useStore.getState().setImportUnknowns(unknowns);
      }),
    );
    unlisteners.push(
      onImportComplete((result) => {
        useStore.getState().setImportResult(result);
      }),
    );

    return () => {
      for (const p of unlisteners) {
        p.then((unlisten) => unlisten());
      }
    };
  }, [importStatus]);

  if (importStatus !== "confirming") return null;

  async function handleStart() {
    let rootPath = useStore.getState().currentArchive?.root ?? null;

    // First-time user: no archive open yet — ask where to store files
    // and open it through the backend so subsequent operations route
    // to the right per-archive DB.
    if (!rootPath) {
      const chosen = await pickFolder();
      if (!chosen) return; // User cancelled the picker
      try {
        rootPath = (await switchArchive(chosen)).root;
      } catch (e) {
        setImportError(e instanceof Error ? e.message : String(e));
        return;
      }
    }

    useStore.getState().setImportRootPath(rootPath);
    setImportStatus("running");
    try {
      // Let the backend filter before copying, which also limits what it deletes.
      await startImport(rootPath, sources, eventsOnly);
    } catch (e) {
      setImportError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
      <div className="w-full max-w-md rounded-lg border border-neutral-700 bg-neutral-900 p-6">
        <h2 className="mb-4 text-lg font-semibold text-neutral-100">
          Import from SD Card
        </h2>

        <div className="mb-4 space-y-2">
          {sources.map((src) => (
            <div
              key={src.label}
              className="flex items-center justify-between rounded-md bg-neutral-800 px-3 py-2 text-sm"
            >
              <div>
                <span className="font-medium text-neutral-200">
                  {src.label.toUpperCase()}
                </span>
                <span className="ml-2 text-neutral-400">{src.path}</span>
                {src.readOnly && (
                  <span className="ml-2 rounded bg-yellow-900 px-1.5 py-0.5 text-xs text-yellow-300">
                    Read-only
                  </span>
                )}
              </div>
              <div className="text-xs text-neutral-500">
                {src.fileCount} files · {formatBytes(src.totalBytes)}
              </div>
            </div>
          ))}
        </div>

        <label className="mb-4 flex cursor-pointer items-start gap-2 rounded-md bg-neutral-800/60 px-3 py-2 text-sm text-neutral-300">
          <input
            type="checkbox"
            checked={eventsOnly}
            onChange={(e) => setEventsOnly(e.target.checked)}
            className="mt-0.5 h-3.5 w-3.5 accent-blue-600"
          />
          <span>
            Only import events
            <span className="mt-0.5 block text-xs text-neutral-400">
              Copies event clips and the normal clip before each event or group
              of events. Works with 70mai, Wolf Box, Thinkware, VIOFO and GM.
            </span>
          </span>
        </label>

        {/* Describe exactly which files will be removed under the selected option. */}
        <p className="mb-4 text-xs text-neutral-400">
          {eventsOnly
            ? "Selected event clips and the clips before them are copied to your library, checked, and then deleted from writable cards. Everything else on the card stays."
            : "Clips and photos are copied to your library, checked, and then deleted from the card. Everything else on the card stays."}
        </p>

        {sources.some((src) => src.detectedKind === "gm") && (
          <p className="mb-4 rounded-md bg-neutral-800 px-3 py-2 text-xs text-neutral-300">
            This camera records AVI files, which Trip Viewer can't play. It keeps
            your AVI files unchanged and also makes an MP4 of each one, with the
            same picture quality. Together they take up twice the space, but you
            can remove the AVI files later in the Manage tab.
          </p>
        )}

        <div className="flex justify-end gap-2">
          <button
            onClick={resetImport}
            className="rounded-md px-4 py-2 text-sm text-neutral-400 hover:text-neutral-200"
          >
            Cancel
          </button>
          <button
            onClick={handleStart}
            className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500"
          >
            Start Import
          </button>
        </div>
      </div>
    </div>
  );
}
