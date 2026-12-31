import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ImportSource,
  ImportProgress,
  ImportPhaseChange,
  ImportWarning,
  UnknownFile,
  UnknownFileDecision,
  ImportResult,
  WipeError,
  WipeErrorAction,
} from "../types/import";

export function discoverSources(): Promise<ImportSource[]> {
  return invoke<ImportSource[]>("discover_sources");
}

export function startImport(
  rootPath: string,
  sources: ImportSource[],
): Promise<void> {
  return invoke("start_import", { rootPath, sources });
}

/**
 * Non-destructive variant of startImport: copy MP4/MOV files from an
 * arbitrary folder into the library, leaving the source folder intact.
 * Same hash-while-copy + verified-destination guarantees as the SD-card
 * flow; emits the same `import:*` events.
 */
export function startFolderImport(
  rootPath: string,
  sourcePath: string,
): Promise<void> {
  return invoke("start_folder_import", { rootPath, sourcePath });
}

export function cancelImport(): Promise<void> {
  return invoke("cancel_import");
}

export function resolveUnknowns(
  decisions: UnknownFileDecision[],
): Promise<void> {
  return invoke("resolve_unknowns", { decisions });
}

// Send the choice for a specific deletion prompt; the backend rejects stale IDs.
export function resolveWipeError(
  id: number,
  action: WipeErrorAction,
): Promise<void> {
  return invoke("resolve_wipe_error", { id, action });
}

// Retrieve a prompt that was emitted before the dialog started listening.
export function pendingWipeError(): Promise<WipeError | null> {
  return invoke<WipeError | null>("pending_wipe_error");
}

export function onWipeError(
  cb: (e: WipeError) => void,
): Promise<UnlistenFn> {
  // The backend waits for an answer after sending this event.
  return listen<WipeError>("import:wipeError", (e) => cb(e.payload));
}

export function onImportPhase(
  cb: (e: ImportPhaseChange) => void,
): Promise<UnlistenFn> {
  return listen<ImportPhaseChange>("import:phase", (e) => cb(e.payload));
}

export function onImportProgress(
  cb: (e: ImportProgress) => void,
): Promise<UnlistenFn> {
  return listen<ImportProgress>("import:progress", (e) => cb(e.payload));
}

export function onImportWarning(
  cb: (e: ImportWarning) => void,
): Promise<UnlistenFn> {
  return listen<ImportWarning>("import:warning", (e) => cb(e.payload));
}

export function onImportUnknowns(
  cb: (e: UnknownFile[]) => void,
): Promise<UnlistenFn> {
  return listen<UnknownFile[]>("import:unknowns", (e) => cb(e.payload));
}

export function onImportComplete(
  cb: (e: ImportResult) => void,
): Promise<UnlistenFn> {
  return listen<ImportResult>("import:complete", (e) => cb(e.payload));
}
