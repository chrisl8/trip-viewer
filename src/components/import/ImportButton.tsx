import { useStore } from "../../state/store";
import { discoverSources, startFolderImport } from "../../ipc/importer";
import { pickFolder } from "../../ipc/dialog";
import { openArchive } from "../../ipc/archive";

export function ImportButton() {
  const importStatus = useStore((s) => s.importStatus);
  const setImportStatus = useStore((s) => s.setImportStatus);
  const setImportSources = useStore((s) => s.setImportSources);
  const setImportError = useStore((s) => s.setImportError);
  const setImportRootPath = useStore((s) => s.setImportRootPath);
  const resetImport = useStore((s) => s.resetImport);
  const currentArchive = useStore((s) => s.currentArchive);
  const setCurrentArchive = useStore((s) => s.setCurrentArchive);

  const busy = importStatus !== "idle" && importStatus !== "complete" && importStatus !== "error";

  /** Resolve the destination archive, opening it via the backend if
   *  no archive is currently active. Returns null if the user cancels
   *  the picker. */
  async function ensureArchiveRoot(prompt: string): Promise<string | null> {
    if (currentArchive) return currentArchive.root;
    const chosen = await pickFolder(prompt);
    if (!chosen) return null;
    try {
      const info = await openArchive(chosen);
      setCurrentArchive(info);
      return info.root;
    } catch (e) {
      setImportError(e instanceof Error ? e.message : String(e));
      return null;
    }
  }

  async function handleSdImport() {
    // Establish destination before touching any SD. Asking up front
    // means the confirm dialog appears with both endpoints (source SD
    // + destination library) already known, instead of surprising the
    // user with a folder picker on Start Import.
    const rootPath = await ensureArchiveRoot("Select your dashcam archive folder");
    if (!rootPath) return; // user cancelled — stay idle, no error
    // Clear the last attempt's error and leftovers so they don't linger.
    resetImport();
    setImportRootPath(rootPath);

    setImportStatus("discovering");
    try {
      const sources = await discoverSources();
      if (sources.length === 0) {
        setImportError("No dashcam SD cards detected. Insert an SD card and try again.");
        return;
      }
      setImportSources(sources);
      setImportStatus("confirming");
    } catch (e) {
      setImportError(e instanceof Error ? e.message : String(e));
    }
  }

  async function handleFolderImport() {
    const sourcePath = await pickFolder("Select the folder of files to import");
    if (!sourcePath) return;

    const rootPath = await ensureArchiveRoot("Select your dashcam archive folder");
    if (!rootPath) return;

    resetImport();
    setImportRootPath(rootPath);
    // Folder import has no confirm step — the user already picked the
    // single source folder, there's nothing to deselect. Go straight
    // to running so the existing event listeners in ImportConfirmDialog
    // attach and the progress UI takes over.
    setImportStatus("running");
    try {
      await startFolderImport(rootPath, sourcePath);
    } catch (e) {
      setImportError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <div className="flex flex-col items-start gap-1">
      <button
        onClick={handleSdImport}
        disabled={busy}
        className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-blue-500 disabled:cursor-not-allowed disabled:opacity-50"
      >
        {importStatus === "discovering" ? "Scanning…" : "Import from SD"}
      </button>
      <button
        onClick={handleFolderImport}
        disabled={busy}
        className="text-xs text-neutral-500 underline-offset-2 hover:text-neutral-300 hover:underline disabled:cursor-not-allowed disabled:opacity-50"
      >
        or import from a folder
      </button>
    </div>
  );
}
