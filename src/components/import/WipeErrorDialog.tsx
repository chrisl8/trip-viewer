import { useEffect, useRef, useState } from "react";
import { resolveWipeError } from "../../ipc/importer";
import type { WipeError, WipeErrorAction } from "../../types/import";
import { watchWipeErrors } from "./watchWipeErrors";

export function WipeErrorDialog() {
  const [prompt, setPrompt] = useState<WipeError | null>(null);
  // Track the submitted prompt by ID: a failed retry can open the next
  // prompt before the previous command's response reaches the UI.
  const [busyId, setBusyId] = useState<number | null>(null);
  const [failure, setFailure] = useState<{ id: number; message: string } | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  // Prevent two rapid clicks from sending conflicting answers.
  const submitting = useRef<number | null>(null);

  useEffect(() => watchWipeErrors(setPrompt), []);

  const id = prompt?.id;
  useEffect(() => {
    if (id === undefined) return;
    // Focus the dialog itself so pressing Enter doesn't accidentally retry deletion.
    const previous = document.activeElement;
    dialogRef.current?.focus();
    return () => {
      // Restore focus to the control the user was using before the dialog.
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, [id]);

  async function respond(action: WipeErrorAction) {
    if (!prompt || submitting.current === prompt.id) return;
    const answered = prompt.id;
    submitting.current = answered;
    setBusyId(answered);
    setFailure(null);
    try {
      await resolveWipeError(answered, action);
      // Preserve a newer prompt if the next deletion failed or a retry failed again.
      setPrompt((current) => (current?.id === answered ? null : current));
    } catch (e) {
      // Keep the dialog visible if the backend couldn't accept the answer.
      setFailure({ id: answered, message: errorMessage(e) });
    } finally {
      if (submitting.current === answered) submitting.current = null;
      setBusyId((current) => (current === answered ? null : current));
    }
  }

  // The window listener needs the latest render's handler without registering
  // again on every render.
  const respondRef = useRef(respond);
  useEffect(() => {
    respondRef.current = respond;
  });

  useEffect(() => {
    if (id === undefined) return;
    function onKeyDown(e: KeyboardEvent) {
      // Stop playback and other window shortcuts while this modal is open.
      e.stopImmediatePropagation();
      if (e.key === "Escape") {
        // Escape uses the safe choice: stop this card's wipe and keep remaining files.
        e.preventDefault();
        if (!e.repeat) void respondRef.current("cancel");
      } else if (e.key === "Tab") {
        // Keep keyboard focus within the modal's action buttons.
        const buttons = Array.from(
          dialogRef.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [],
        );
        e.preventDefault();
        if (buttons.length === 0) return;
        const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const next = e.shiftKey
          ? (index <= 0 ? buttons.length - 1 : index - 1)
          : (index + 1) % buttons.length;
        buttons[next].focus();
      } else if (e.repeat && (e.key === "Enter" || e.code === "Space")) {
        // Holding a key must not answer successive deletion prompts.
        e.preventDefault();
      }
    }
    // Capture before existing window-level keyboard shortcuts receive the event.
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [id]);

  if (!prompt) return null;
  const busy = busyId === prompt.id;

  return (
    <div className="fixed inset-0 z-[60] flex items-center justify-center bg-black/60">
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="wipe-error-title"
        aria-describedby="wipe-error-description"
        tabIndex={-1}
        className="w-full max-w-md rounded-lg border border-neutral-700 bg-neutral-900 p-6 outline-none"
      >
        <h2 id="wipe-error-title" className="mb-2 text-lg font-semibold text-neutral-100">
          Couldn't delete a file from the SD card
        </h2>
        <p id="wipe-error-description" className="mb-3 text-xs text-neutral-400">
          Your footage was copied and verified. This file on {prompt.sourceLabel} couldn't
          be deleted. Close any program using the file and retry, skip this file,
          or stop removing files from this card. Either way, the copied footage
          will still be saved to your library.
        </p>

        <div className="mb-4 rounded-md bg-neutral-800 px-3 py-2">
          <div className="break-all text-sm text-neutral-200">{prompt.path}</div>
          <div className="mt-1 break-words text-xs text-red-400">{prompt.error}</div>
        </div>

        {failure?.id === prompt.id && (
          <p role="alert" className="mb-3 text-xs text-red-400">{failure.message}</p>
        )}

        <div className="flex justify-end gap-2">
          <button
            disabled={busy}
            onClick={() => void respond("cancel")}
            className="rounded-md px-4 py-2 text-sm text-neutral-400 hover:text-neutral-200 disabled:opacity-50"
            title="Keep this and the remaining files on this card."
          >
            Cancel wipe
          </button>
          <button
            disabled={busy}
            onClick={() => void respond("skip")}
            className="rounded-md bg-neutral-700 px-4 py-2 text-sm font-medium text-neutral-100 hover:bg-neutral-600 disabled:opacity-50"
            title="Leave this file on the card and continue with the remaining files."
          >
            Skip
          </button>
          <button
            disabled={busy}
            onClick={() => void respond("retry")}
            className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500 disabled:opacity-50"
            title="Try deleting this file again."
          >
            Retry
          </button>
        </div>
      </div>
    </div>
  );
}

// Backend errors are serialized as either strings or structured objects.
function errorMessage(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  if (e && typeof e === "object" && "message" in e && typeof e.message === "string") {
    return e.message;
  }
  return "Couldn't send your choice. Please try again.";
}
