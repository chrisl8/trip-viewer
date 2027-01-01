import {
  onImportComplete,
  onImportPhase,
  onImportProgress,
  onImportUnknowns,
  onImportWarning,
} from "../ipc/importer";
import { useStore } from "../state/store";

let listening: Promise<unknown> | null = null;

/** Wait for this before starting an import. A quick import can finish before
 *  a listener is ready, and then its window would stay open forever. The
 *  listeners stay for good, also while the user decides about unknown files. */
export function listenForImport(): Promise<unknown> {
  listening ??= Promise.all([
    onImportPhase((phase) => useStore.getState().setImportPhase(phase)),
    onImportProgress((progress) => useStore.getState().setImportProgress(progress)),
    onImportWarning((warning) => useStore.getState().addImportWarning(warning)),
    onImportUnknowns((unknowns) => useStore.getState().setImportUnknowns(unknowns)),
    onImportComplete((result) => useStore.getState().setImportResult(result)),
  ]).catch((e) => {
    listening = null;
    throw e;
  });
  return listening;
}
