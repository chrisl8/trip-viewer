import { useEffect, useRef, useState } from "react";
import { resolveWipeConfirm } from "../../ipc/importer";
import type { WipeConfirmRequest } from "../../types/import";
import { watchWipeConfirm } from "./watchWipeConfirm";
import { formatBytes } from "../../utils/format";

export function WipeConfirmDialog() {
  const [prompt, setPrompt] = useState<WipeConfirmRequest | null>(null);
  // Track the submitted prompt by ID: the next card can open its
  // prompt before the previous command's response reaches the UI.
  const [busyId, setBusyId] = useState<number | null>(null);
  const [failure, setFailure] = useState<{ id: number; message: string } | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const keepRef = useRef<HTMLButtonElement>(null);
  // Prevent two rapid clicks from sending conflicting answers.
  const submitting = useRef<number | null>(null);

  useEffect(() => watchWipeConfirm(setPrompt), []);

  const id = prompt?.id;
  useEffect(() => {
    if (id === undefined) return;
    // Focus Keep files so the default keyboard action preserves the originals.
    const previous = document.activeElement;
    keepRef.current?.focus();
    return () => {
      // Restore focus to the control the user was using before the dialog.
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, [id]);

  async function respond(action: boolean) {
    if (!prompt || submitting.current === prompt.id) return;
    const answered = prompt.id;
    submitting.current = answered;
    setBusyId(answered);
    setFailure(null);
    try {
      await resolveWipeConfirm(answered, action);
      // Preserve a newer prompt if the next card is already waiting for a decision.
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
        // Escape dismisses the dialog and keeps all files on the card.
        e.preventDefault();
        if (!e.repeat) void respondRef.current(false);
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
    <div
      className="fixed inset-0 z-[60] flex items-center justify-center bg-black/60"
      onClick={(e) => {
        // Dismissing by clicking outside the dialog is equivalent to keeping the files.
        if (e.target === e.currentTarget) void respond(false);
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="wipe-confirm-title"
        aria-describedby="wipe-confirm-description"
        tabIndex={-1}
        className="w-full max-w-md rounded-lg border border-neutral-700 bg-neutral-900 p-6 outline-none"
      >
        <h2 id="wipe-confirm-title" className="mb-2 text-lg font-semibold text-neutral-100">
          Delete imported files from the SD card?
        </h2>
        <p id="wipe-confirm-description" className="mb-3 text-sm text-neutral-300">
          Copied and verified {prompt.filesStaged} {prompt.filesStaged === 1 ? "file" : "files"}{" "}
          ({formatBytes(prompt.bytesStaged)}) from {prompt.sourceLabel}.
        </p>
        <div className="mb-4 break-all rounded-md bg-neutral-800 px-3 py-2 text-xs text-neutral-300">
          {prompt.sourcePath}
        </div>
        <p className="mb-4 text-xs text-neutral-400">
          Deleting frees space on this card. The imported clips and photos are
          removed; folders, settings and other files stay. Whether you keep or
          delete them, the copied files will be saved to your library.
        </p>

        {failure?.id === prompt.id && (
          <p role="alert" className="mb-3 text-xs text-red-400">{failure.message}</p>
        )}

        <div className="flex justify-end gap-2">
          <button
            ref={keepRef}
            disabled={busy}
            onClick={() => void respond(false)}
            className="rounded-md bg-neutral-700 px-4 py-2 text-sm font-medium text-neutral-100 hover:bg-neutral-600 disabled:opacity-50"
          >
            Keep files on card
          </button>
          <button
            disabled={busy}
            onClick={() => void respond(true)}
            className="rounded-md bg-red-700 px-4 py-2 text-sm font-medium text-white hover:bg-red-600 disabled:opacity-50"
          >
            Delete from card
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
