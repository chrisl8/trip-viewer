import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { TripLoader } from "./components/loader/TripLoader";
import { TripList } from "./components/loader/TripList";
import { HevcSupportGate } from "./components/video/HevcSupportGate";
import { MainNavTabs } from "./components/MainNavTabs";
import { PlayerShell } from "./components/video/PlayerShell";
import { UpdateChecker } from "./components/UpdateChecker";
import { KeyboardShortcutsHelp } from "./components/KeyboardShortcutsHelp";
import { ImportButton } from "./components/import/ImportButton";
import { ImportConfirmDialog } from "./components/import/ImportConfirmDialog";
import { ImportProgress } from "./components/import/ImportProgress";
import { UnknownFilesDialog } from "./components/import/UnknownFilesDialog";
// Always mounted so the pre-deletion question is received during every SD import.
import { WipeConfirmDialog } from "./components/import/WipeConfirmDialog";
import { ImportSummary } from "./components/import/ImportSummary";
import { IssuesView } from "./components/issues/IssuesView";
import { ScanView } from "./components/scan/ScanView";
import { ManageView } from "./components/manage/ManageView";
import { PlacesView } from "./components/places/PlacesView";
import { TimelapseView } from "./components/timelapse/TimelapseView";
import { SettingsView } from "./components/settings/SettingsView";
import { VideoDisplayTrial } from "./components/settings/VideoDisplayTrial";
import { useStore } from "./state/store";
import { formatBytes } from "./utils/format";
import { loadGps } from "./utils/loadGps";
import { KIND_META, kindCounts } from "./utils/issueKinds";
import {
  onScanStart,
  onScanProgress,
  onScanDone,
} from "./ipc/scanner";
import {
  onTimelapseStart,
  onTimelapseProgress,
  onTimelapseDone,
  onTimelapseScanning,
  onTimelapseGpuWait,
} from "./ipc/timelapse";
import {
  getStartupStatus,
  onStartupDone,
  onStartupProgress,
  type StartupSnapshot,
} from "./ipc/startup";
import { getSpeedUnit } from "./ipc/speedUnit";
import { StartupSplash } from "./components/StartupSplash";

function App() {
  const trips = useStore((s) => s.trips);
  const scanErrors = useStore((s) => s.scanErrors);
  const status = useStore((s) => s.status);
  const error = useStore((s) => s.error);
  const importError = useStore((s) => s.importError);
  const resetImport = useStore((s) => s.resetImport);
  const setVideoPort = useStore((s) => s.setVideoPort);
  const mainView = useStore((s) => s.mainView);
  const setMainView = useStore((s) => s.setMainView);
  const librarySummary = useStore((s) => s.librarySummary);
  const reclaimableFilter = useStore((s) => s.reclaimableFilter);
  const setReclaimableFilter = useStore((s) => s.setReclaimableFilter);
  const currentArchive = useStore((s) => s.currentArchive);
  const libraryFirstLoadDone = useStore((s) => s.libraryFirstLoadDone);
  const archiveSwitch = useStore((s) => s.archiveSwitch);
  const [showShortcuts, setShowShortcuts] = useState(false);
  const [version, setVersion] = useState("");
  const [startup, setStartup] = useState<StartupSnapshot | null>(null);

  // However the open trip changed: picked, merged, rescanned, or next in line
  // after a delete.
  const loadedTrip = useStore((s) =>
    s.trips.find((t) => t.id === s.loadedTripId),
  );
  useEffect(() => {
    if (loadedTrip) void loadGps(loadedTrip);
  }, [loadedTrip]);

  useEffect(() => {
    getVersion().then(setVersion);
    invoke<number>("get_video_port")
      .then((port) => setVideoPort(port))
      .catch((e) => console.error("get_video_port failed", e));
    // Hydrate the active archive from the backend so the rest of the
    // app knows whether to render the empty state vs the trip list.
    // Backend opened the last archive in setup() if reachable. If
    // there's no archive open we mark the library "first load done"
    // immediately — there's nothing to load and the sidebar would
    // otherwise spin forever.
    void import("./ipc/archive")
      .then(({ currentArchive }) => currentArchive())
      .then((info) => {
        useStore.getState().setCurrentArchive(info);
        if (!info) {
          useStore.setState({ libraryFirstLoadDone: true });
        }
      })
      .catch((e) => {
        console.error("currentArchive hydration failed", e);
        useStore.setState({ libraryFirstLoadDone: true });
      });
    void useStore.getState().loadUserApplicableTags();
    getSpeedUnit()
      .then(({ saved, auto }) =>
        useStore.setState({ speedUnit: saved === "auto" ? auto : saved }),
      )
      .catch((e) => console.error("speed unit not loaded", e));
    void useStore.getState().refreshPlaces();
    // Load ffmpeg path + capabilities eagerly so that by the time the
    // user navigates into TimelapseView the store already reflects the
    // persisted value. Without this, the config modal auto-opens on a
    // racing null value and *looks* like persistence is broken.
    void useStore.getState().refreshTimelapseSettings();
    // Load timelapse jobs eagerly: needed by PlayerShell to play
    // archive-only trips (segments deleted, only the timelapse
    // remains) and by the segment-delete flow to know whether to keep
    // a now-empty trip alive in the sidebar.
    void useStore.getState().refreshTimelapseJobs();
    // Archive-only trips are merged by `setScanResult` after the
    // initial auto-scan completes (see TripLoader). Doing it here too
    // caused a confusing intermediate state where the sidebar briefly
    // showed only the 1 archive-only trip before the dozens of real
    // ones landed a second later.
    // Library-wide totals — populated from the DB without needing a
    // scan first, so the sidebar shows real numbers immediately.
    void useStore.getState().refreshLibrarySummary();
  }, [setVideoPort]);

  // Startup splash: subscribe FIRST so we don't miss events emitted
  // between the initial snapshot query and the listener attaching,
  // then seed state from the snapshot. Backend marks the snapshot
  // `done` immediately when there's nothing to do, in which case the
  // splash never renders.
  useEffect(() => {
    let cancelled = false;
    const unlisteners: Promise<() => void>[] = [];
    unlisteners.push(
      onStartupProgress((s) => {
        if (!cancelled) setStartup(s);
      }),
    );
    unlisteners.push(
      onStartupDone((s) => {
        if (!cancelled) setStartup(s);
        // Startup runs `flag_missing_outputs`, which flips any
        // timelapse_jobs row whose output file is missing on disk
        // from done → failed. Re-pull the jobs list so the Trips
        // table and Overall coverage reflect those transitions
        // (otherwise the stale done rows shown at first mount
        // continue to offer a Play button that 404s).
        void useStore.getState().refreshTimelapseJobs();
      }),
    );
    getStartupStatus()
      .then((s) => {
        if (!cancelled) setStartup(s);
      })
      .catch((e) => console.error("getStartupStatus failed", e));
    return () => {
      cancelled = true;
      for (const p of unlisteners) {
        p.then((unlisten) => unlisten());
      }
    };
  }, []);

  // Attach scan-pipeline event listeners at the app root so progress
  // updates keep flowing even when the user navigates away from ScanView.
  useEffect(() => {
    const unlisteners: Promise<() => void>[] = [];
    unlisteners.push(
      onScanStart((e) => {
        useStore.setState({
          scanRunning: true,
          scanStartTotal: e.total,
          scanStartMs: Date.now(),
          scanProgress: {
            total: e.total,
            done: 0,
            failed: 0,
            currentSegmentId: null,
            currentScanId: null,
          },
          scanLastResult: null,
        });
      }),
    );
    unlisteners.push(
      onScanProgress((p) => {
        useStore.setState({ scanProgress: p });
      }),
    );
    unlisteners.push(
      onScanDone((result) => {
        useStore.setState({
          scanRunning: false,
          scanLastResult: result,
        });
        // Fresh tags landed — refresh sidebar badges and the selected
        // trip's per-segment tags if one is open.
        const state = useStore.getState();
        void state.refreshTripTagCounts();
        if (state.selectedTripId) {
          void state.refreshTripTags(state.selectedTripId);
        }
      }),
    );
    return () => {
      for (const p of unlisteners) {
        p.then((unlisten) => unlisten());
      }
    };
  }, []);

  // Timelapse-pipeline listeners. Keeps progress flowing even when the
  // user navigates away from TimelapseView.
  useEffect(() => {
    const unlisteners: Promise<() => void>[] = [];
    unlisteners.push(
      onTimelapseScanning((active) => {
        useStore.setState({ timelapseScanning: active });
      }),
    );
    unlisteners.push(
      onTimelapseGpuWait((waiting) => {
        useStore.setState({ timelapseGpuWaiting: waiting });
      }),
    );
    unlisteners.push(
      onTimelapseStart((e) => {
        useStore.setState({
          timelapseRunning: true,
          timelapseStartMs: Date.now(),
          timelapseProgress: {
            total: e.total,
            done: 0,
            failed: 0,
            inProgress: 0,
            currentTripId: null,
            currentTier: null,
            currentChannel: null,
          },
          timelapseLastResult: null,
        });
      }),
    );
    unlisteners.push(
      onTimelapseProgress((p) => {
        useStore.setState({ timelapseProgress: p });
      }),
    );
    unlisteners.push(
      onTimelapseDone((result) => {
        useStore.setState({
          timelapseRunning: false,
          timelapseScanning: false,
          timelapseLastResult: result,
        });
        // Jobs list may have new rows — refresh so the trip table
        // reflects the latest statuses.
        void useStore.getState().refreshTimelapseJobs();
        // The rebuild also persisted fresh trip-stitched GPS. Re-load it
        // for the trip currently open so the map + speed graph populate
        // immediately, instead of staying empty until the user closes
        // and reopens the trip.
        const { loadedTripId } = useStore.getState();
        if (loadedTripId) {
          void useStore.getState().refreshTripGps(loadedTripId);
        }
      }),
    );
    return () => {
      for (const p of unlisteners) {
        p.then((unlisten) => unlisten());
      }
    };
  }, []);

  const issueCount = scanErrors.length;
  const issuesOpen = mainView === "issues";
  const issueBreakdown = kindCounts(scanErrors);

  // Keep the splash up until both backend startup work AND the initial
  // library scan have completed. The scan can run for several seconds
  // on a big archive, and the sidebar's small "Loading library…" hint
  // is easy to miss on a large display — meanwhile Import from SD and
  // Open archive would otherwise be live and could race against the
  // in-flight scan. `libraryLoading` is gated on `currentArchive` so
  // we don't flash a splash before hydration tells us there's an
  // archive to load.
  //
  // Switching archives shows it too. The old trips stay in the sidebar
  // until the new ones are read, and must not be used with the new archive.
  const libraryLoading =
    (currentArchive != null && !libraryFirstLoadDone) ||
    archiveSwitch?.phase === "scanning";
  const openingArchive =
    archiveSwitch?.phase === "opening" ? archiveSwitch.name : null;
  const startupRunning = !!(startup && !startup.done);
  const showSplash = startupRunning || libraryLoading || openingArchive !== null;

  return (
    <>
    {/* Outside the gate and above the splash: whether the window can be
        seen at all has to be settled before anything else. */}
    <VideoDisplayTrial />
    <HevcSupportGate>
    <>
    {showSplash && (
      <StartupSplash
        snapshot={startup ?? { tasks: [], done: false }}
        libraryLoading={libraryLoading}
        openingArchive={openingArchive}
      />
    )}
    <div className="flex h-full">
      <aside className="flex w-72 flex-col border-r border-neutral-800">
        <header className="flex flex-col gap-3 border-b border-neutral-800 p-3">
          <h1 className="text-sm font-semibold tracking-tight">Trip Viewer</h1>
          <TripLoader />
          <ImportButton />
          {importError && (
            <div className="flex items-start gap-2 rounded-md bg-red-950 px-2 py-1 text-xs text-red-300">
              <span className="flex-1">{importError}</span>
              <button onClick={resetImport} className="shrink-0 text-red-500 hover:text-red-300">
                ×
              </button>
            </div>
          )}
          {status === "ready" && trips.length > 0 && (
            <div className="flex flex-col gap-0.5 text-xs text-neutral-500">
              <div>
                {trips.length} trips ·{" "}
                {trips.reduce((n, t) => n + t.segments.length, 0)} segments
                {issueCount > 0 && (
                  <button
                    onClick={() => setMainView(issuesOpen ? "player" : "issues")}
                    className={
                      issuesOpen
                        ? "ml-1 text-yellow-300 hover:text-yellow-200"
                        : "ml-1 text-yellow-500 hover:text-yellow-400"
                    }
                    title={issuesOpen ? "Close issues view" : "Open issues view"}
                  >
                    · {issueCount} {issueCount === 1 ? "issue" : "issues"}{" "}
                    {issuesOpen ? "◧" : "▸"}
                  </button>
                )}
              </div>
              <StorageSummaryLine
                summary={librarySummary}
                filterActive={reclaimableFilter}
                onToggleReclaim={() =>
                  setReclaimableFilter(!reclaimableFilter)
                }
              />
              {issueCount > 0 && issueBreakdown.length > 0 && (
                <div className="flex flex-wrap gap-x-2 text-[11px] text-neutral-600">
                  {issueBreakdown.slice(0, 3).map(({ kind, count }) => (
                    <span key={kind}>
                      {count} {KIND_META[kind].label.toLowerCase()}
                    </span>
                  ))}
                  {issueBreakdown.length > 3 && (
                    <span>+{issueBreakdown.length - 3} more</span>
                  )}
                </div>
              )}
            </div>
          )}
          {status === "ready" && trips.length === 0 && (
            <div className="rounded-md bg-yellow-950 px-2 py-1 text-xs text-yellow-300">
              No trips found in this folder. Check that it contains MP4 or MOV
              files from a supported dashcam, with their original names.
            </div>
          )}
          {error && (
            <div className="rounded-md bg-red-950 px-2 py-1 text-xs text-red-300">
              {error}
            </div>
          )}
        </header>
        <ImportProgress />
        <TripList />
        <footer className="flex items-center justify-between gap-2 border-t border-neutral-800 px-3 py-2.5">
          <span className="text-xs text-neutral-500">v{version}</span>
          <div className="flex items-center gap-3">
            <button
              onClick={() =>
                void openUrl("https://github.com/chrisl8/trip-viewer/issues")
              }
              title="Open the GitHub issues page in your browser. If the app crashed, please attach the panic log from the app's data folder (logs/panic.log)."
              className="text-xs text-neutral-400 hover:text-neutral-200"
            >
              Report a bug
            </button>
            <button
              onClick={() => setShowShortcuts(true)}
              className="text-xs text-neutral-400 hover:text-neutral-200"
            >
              Keyboard shortcuts
            </button>
          </div>
        </footer>
      </aside>

      <main className="flex flex-1 flex-col overflow-hidden">
        <MainNavTabs />
        <div className="flex flex-1 flex-col overflow-hidden">
          {mainView === "issues" ? (
            <IssuesView />
          ) : mainView === "scan" ? (
            <ScanView />
          ) : mainView === "manage" ? (
            <ManageView />
          ) : mainView === "places" ? (
            <PlacesView />
          ) : mainView === "settings" ? (
            <SettingsView />
          ) : mainView === "timelapse" ? (
            <TimelapseView />
          ) : (
            <PlayerShell />
          )}
        </div>
      </main>
    </div>
    {showShortcuts && (
      <KeyboardShortcutsHelp onClose={() => setShowShortcuts(false)} />
    )}
    <ImportConfirmDialog />
    <UnknownFilesDialog />
    {/* Ask whether to keep or delete imported files on the SD card. */}
    <WipeConfirmDialog />
    <ImportSummary />
    <UpdateChecker />
    </>
    </HevcSupportGate>
    </>
  );
}

function StorageSummaryLine({
  summary,
  filterActive,
  onToggleReclaim,
}: {
  summary: ReturnType<typeof useStore.getState>["librarySummary"];
  filterActive: boolean;
  onToggleReclaim: () => void;
}) {
  if (!summary || summary.totalBytes === 0) return null;
  const reclaimable = summary.reclaimableBytes;
  return (
    <div>
      {formatBytes(summary.totalBytes)} used
      {reclaimable > 0 && (
        <>
          {" · "}
          <button
            onClick={onToggleReclaim}
            className={
              filterActive
                ? "text-emerald-300 hover:text-emerald-200"
                : "text-emerald-500 hover:text-emerald-400"
            }
            title={
              filterActive
                ? "Show all trips again"
                : "Show only trips whose originals can be reclaimed (timelapse already encoded)"
            }
          >
            {formatBytes(reclaimable)} reclaimable {filterActive ? "◧" : "▸"}
          </button>
        </>
      )}
    </div>
  );
}

export default App;
