import { useEffect, useState } from "react";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { openUrl } from "@tauri-apps/plugin-opener";
import { invoke } from "@tauri-apps/api/core";

const DOWNLOAD_PAGE = "https://github.com/chrisl8/trip-viewer/releases/latest";

export function UpdateChecker() {
  const [update, setUpdate] = useState<Update | null>(null);
  const [status, setStatus] = useState<"idle" | "downloading" | "error">(
    "idle",
  );
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [dismissed, setDismissed] = useState(false);
  // A Flatpak can't replace itself, so it links to the download instead.
  const [flatpak, setFlatpak] = useState(false);

  useEffect(() => {
    Promise.all([check(), invoke<boolean>("running_in_flatpak")])
      .then(([u, inFlatpak]) => {
        setFlatpak(inFlatpak);
        if (u?.available) setUpdate(u);
      })
      .catch((err) => {
        console.error("Update check failed:", err);
      });
  }, []);

  if (!update || dismissed) return null;

  const handleUpdate = async () => {
    try {
      setStatus("downloading");
      await update.downloadAndInstall();
      await relaunch();
    } catch (err) {
      console.error("Update install failed:", err);
      setErrorMessage(err instanceof Error ? err.message : String(err));
      setStatus("error");
    }
  };

  return (
    <div className="fixed bottom-4 right-4 z-50 flex items-center gap-3 rounded-lg border border-neutral-700 bg-neutral-900 px-4 py-3 text-sm shadow-lg">
      {status === "error" ? (
        <div className="flex max-w-md flex-col gap-1">
          <div className="flex items-center gap-3">
            <span className="text-red-400">Update failed.</span>
            <button
              onClick={() => setDismissed(true)}
              className="text-neutral-500 hover:text-neutral-300"
            >
              Dismiss
            </button>
          </div>
          {errorMessage && (
            <span className="break-words text-xs text-neutral-500">
              {errorMessage}
            </span>
          )}
        </div>
      ) : status === "downloading" ? (
        <span className="text-neutral-300">Downloading update...</span>
      ) : (
        <>
          <span className="text-neutral-300">
            v{update.version} available
          </span>
          <button
            onClick={flatpak ? () => void openUrl(DOWNLOAD_PAGE) : handleUpdate}
            className="rounded bg-blue-600 px-3 py-1 text-xs font-medium text-white hover:bg-blue-500"
          >
            {flatpak ? "Download" : "Update & Restart"}
          </button>
          <button
            onClick={() => setDismissed(true)}
            className="text-neutral-500 hover:text-neutral-300"
          >
            Later
          </button>
        </>
      )}
    </div>
  );
}
