import { useStore } from "../../state/store";
import { scanFolder } from "../../ipc/scanner";
import { formatBytes } from "../../utils/format";
import { plural } from "../../utils/tripSummary";
import type { SourceResult } from "../../types/import";

/** After an events-only import, what someone would lose by clearing the card. */
function LeftOnCard({ source }: { source: SourceResult }) {
  const left = [
    source.clipsLeft > 0 && plural(source.clipsLeft, "clip"),
    source.photosLeft > 0 && plural(source.photosLeft, "photo"),
  ].filter(Boolean);
  if (left.length === 0) return null;
  const one = source.clipsLeft + source.photosLeft === 1;
  return (
    <p className="mt-2 text-xs text-yellow-400">
      {left.join(" and ")} {one ? "is" : "are"} still on the card and not in your
      library, because you chose to import only events. To keep{" "}
      {one ? "it" : "them"}, import again without that option before you format
      the card or the camera records over {one ? "it" : "them"}.
    </p>
  );
}

export function ImportSummary() {
  const importStatus = useStore((s) => s.importStatus);
  const result = useStore((s) => s.importResult);
  const currentArchive = useStore((s) => s.currentArchive);
  const resetImport = useStore((s) => s.resetImport);
  const setScanResult = useStore((s) => s.setScanResult);
  const setStatus = useStore((s) => s.setStatus);

  if (importStatus !== "complete" || !result) return null;

  function handleClose() {
    // The active archive's root is the canonical scan path. Import
    // routes everything into <archive>/Videos and <archive>/Photos,
    // and scan_folder walks recursively, so we hand it the archive
    // root directly.
    const root = currentArchive?.root ?? null;

    // Dismiss the modal first so the click feels responsive. The rescan runs
    // in the background; the sidebar's "Scanning…" indicator (status="loading")
    // shows progress, and the trip list updates when the scan resolves.
    resetImport();
    if (root) {
      setStatus("loading");
      scanFolder(root)
        .then(setScanResult)
        .catch(() => {
          // Ignore scan errors on close
        });
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
      <div className="w-full max-w-md rounded-lg border border-neutral-700 bg-neutral-900 p-6">
        <h2 className="mb-4 text-lg font-semibold text-neutral-100">
          {result.sources.some((src) => src.error)
            ? "Import Didn't Finish"
            : result.sources.some((src) => src.unreadable.length > 0)
              ? "Import Finished With Problems"
              : result.sources.some((src) => src.eventsOnly)
                ? "Events Imported"
                : "Import Complete"}
        </h2>

        <div className="space-y-3">
          {result.sources.map((src) => (
            <div
              key={src.sourceLabel || "default"}
              className="rounded-md bg-neutral-800 p-3 text-sm"
            >
              {src.sourceLabel && (
                <div className="mb-2 font-medium text-neutral-200">
                  {src.sourceLabel.toUpperCase()}
                  {src.readOnly && (
                    <span className="ml-2 text-xs text-yellow-400">
                      read-only
                    </span>
                  )}
                </div>
              )}

              {src.error ? (
                <div className="text-red-400">{src.error}</div>
              ) : src.noFiles ? (
                <div className="text-neutral-500">
                  {src.eventsOnly && src.clipsLeft > 0
                    ? "No events found, so nothing was imported"
                    : "No files found"}
                </div>
              ) : (
                <div className="grid grid-cols-2 gap-x-4 gap-y-1 text-xs">
                  <span className="text-neutral-400">Files staged</span>
                  <span className="text-neutral-200">
                    {src.filesStaged} ({formatBytes(src.bytesStaged)})
                  </span>
                  <span className="text-neutral-400">Videos moved</span>
                  <span className="text-neutral-200">{src.videosMoved}</span>
                  <span className="text-neutral-400">Photos moved</span>
                  <span className="text-neutral-200">{src.photosMoved}</span>
                  {src.dupsSkipped > 0 && (
                    <>
                      <span className="text-neutral-400">Duplicates skipped</span>
                      <span className="text-neutral-200">{src.dupsSkipped}</span>
                    </>
                  )}
                  {src.avisKept > 0 && (
                    <>
                      <span className="text-neutral-400">Original AVI files kept</span>
                      <span className="text-neutral-200">{src.avisKept}</span>
                    </>
                  )}
                  {src.unfinishedTrashed > 0 && (
                    <>
                      <span className="text-neutral-400">Unfinished clips moved to trash</span>
                      <span className="text-neutral-200">{src.unfinishedTrashed}</span>
                    </>
                  )}
                  {src.unknownFiles > 0 && (
                    <>
                      <span className="text-neutral-400">Unknown files</span>
                      <span className="text-neutral-200">{src.unknownFiles}</span>
                    </>
                  )}
                  {(src.earliestDate || src.latestDate) && (
                    <>
                      <span className="text-neutral-400">Date range</span>
                      <span className="text-neutral-200">
                        {src.earliestDate === src.latestDate
                          ? src.earliestDate
                          : `${src.earliestDate} — ${src.latestDate}`}
                      </span>
                    </>
                  )}
                  <span className="text-neutral-400">Removed from source</span>
                  {src.keptOnCard ? (
                    <span className="text-neutral-200">No, kept as you chose</span>
                  ) : (
                    <span className={src.sourceWiped ? "text-green-400" : "text-yellow-400"}>
                      {src.sourceWiped ? "Yes" : src.notRemoved.length > 0 ? "Not all" : "No"}
                    </span>
                  )}
                  {src.filesLeft > 0 && (
                    <>
                      <span className="text-neutral-400">Other files left on card</span>
                      <span className="text-neutral-200">{src.filesLeft}</span>
                    </>
                  )}
                </div>
              )}

              {!src.error && src.eventsOnly && <LeftOnCard source={src} />}

              {src.avisKept > 0 && (
                <p className="mt-2 text-xs text-neutral-400">
                  Trip Viewer plays the MP4 copies it made. Your AVI files are
                  unchanged, in the "AVI originals" folder of your library. To
                  free up space, you can remove them in the Manage tab.
                </p>
              )}

              {src.unreadable.length > 0 && (
                <div className="mt-2 text-xs text-yellow-400">
                  <p>
                    {src.unreadable.length === 1
                      ? "1 item couldn't be read, so it was skipped."
                      : `${src.unreadable.length} items couldn't be read, so they were skipped.`}{" "}
                    Nothing was deleted from the card or folder. The card, its
                    reader or the drive may be failing, so copy anything you
                    want to keep to another drive soon.
                  </p>
                  <ul className="mt-1 max-h-32 space-y-0.5 overflow-y-auto break-all text-neutral-400">
                    {src.unreadable.map((file) => (
                      <li key={file}>{file}</li>
                    ))}
                  </ul>
                </div>
              )}

              {src.notRemoved.length > 0 && (
                <div className="mt-2 text-xs text-yellow-400">
                  <p>
                    {src.notRemoved.length === 1
                      ? "1 imported file couldn't be deleted from the card."
                      : `${src.notRemoved.length} imported files couldn't be deleted from the card.`}{" "}
                    Nothing is lost: everything was copied and checked first.
                    You can delete what is still on the card yourself.
                  </p>
                  <ul className="mt-1 max-h-32 space-y-0.5 overflow-y-auto break-all text-neutral-400">
                    {src.notRemoved.map((file) => (
                      <li key={file}>{file}</li>
                    ))}
                  </ul>
                </div>
              )}

              {src.warnings.length > 0 && (
                <div className="mt-2 max-h-40 space-y-1 overflow-y-auto">
                  {src.warnings.map((w, i) => (
                    <div key={i} className="text-xs text-yellow-400">
                      {w}
                    </div>
                  ))}
                </div>
              )}
            </div>
          ))}
        </div>

        {result.logPath && (
          <div className="mt-3 truncate text-xs text-neutral-500" title={result.logPath}>
            Log: {result.logPath}
          </div>
        )}

        <div className="mt-4 flex justify-end">
          <button
            onClick={handleClose}
            className="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-500"
          >
            Close
          </button>
        </div>
      </div>
    </div>
  );
}
