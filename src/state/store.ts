import { create } from "zustand";
import type { GpsPoint, ScanError, Tag, Trip } from "../types/model";
import type {
  ImportSource,
  ImportPhaseChange,
  ImportProgress,
  ImportWarning,
  UnknownFile,
  ImportResult,
} from "../types/import";
import type { TagsSlice } from "./tagsSlice";
import type { ScanSlice } from "./scanSlice";
import type { TimelapseSlice } from "./timelapseSlice";
import {
  deleteSegmentsToTrash as ipcDeleteSegmentsToTrash,
  getTagsForTrip,
  getTagCountsByTrip,
  listUserApplicableTags,
  type DeleteFailure,
} from "../ipc/tags";
import { listPlaces } from "../ipc/places";
import { forgetDeletedSegments } from "../ipc/issues";
import { dropDeletedFiles } from "../utils/deletedFiles";
import {
  assessTripMerge as ipcAssessTripMerge,
  deleteTrip as ipcDeleteTrip,
  listArchiveOnlyTrips,
  mergeTrips as ipcMergeTrips,
  type MergeReport,
  type TimelapseMergeAssessment,
  type TimelapseMergeStrategy,
} from "../ipc/trips";
import {
  startAnalysisScan as ipcStartScan,
  cancelAnalysisScan as ipcCancelScan,
  listScanCoverage as ipcListScanCoverage,
} from "../ipc/scanner";
import {
  cancelTimelapse as ipcCancelTimelapse,
  countOrphanTimelapseFiles as ipcCountOrphanTimelapseFiles,
  getTimelapseSettings as ipcGetTimelapseSettings,
  listTimelapseJobs as ipcListTimelapseJobs,
  startTimelapse as ipcStartTimelapse,
} from "../ipc/timelapse";
import {
  getLibraryStorageSummary as ipcGetLibraryStorageSummary,
  type LibraryStorageSummary,
} from "../ipc/library";
import { loadTripGps as ipcLoadTripGps } from "../ipc/gps";
import type { CurveSegment } from "../utils/speedCurve";
import type { SpeedUnit } from "../utils/speedUnit";
import { selectionRange } from "../utils/tripSelection";
import {
  type ManageFilter,
  type ManageSortKey,
  NO_FILTER,
} from "../utils/manageRows";

export type AppStatus = "idle" | "loading" | "ready" | "error";

export interface DeleteOutcome {
  failures: DeleteFailure[];
}

export interface ManageState {
  filter: ManageFilter;
  sort: { key: ManageSortKey; descending: boolean };
  /** Trips whose clips are listed. */
  expanded: Set<string>;
  /** Ticked clips. Ticked trips are the shared `selectedTripIds`. */
  clipIds: Set<string>;
}

export type MainView =
  | "player"
  | "issues"
  | "scan"
  | "manage"
  | "places"
  | "settings"
  | "timelapse";

export interface LibrarySlice {
  trips: Trip[];
  selectedTripId: string | null;
  scanErrors: ScanError[];
  gpsByFile: Record<string, GpsPoint[]>;
  /** The unit to show speeds in, with "Automatic" already worked out. */
  speedUnit: SpeedUnit;
  /** Clips whose GPS was read, while the open trip is still being read. */
  gpsProgress: { done: number; total: number } | null;
  /** Trip-stitched GPS loaded from the DB at trip-select time. Present
   *  for trips whose timelapse encode has persisted GPS via migration
   *  0012's `trip_gps` table. Absent key → fall back to gpsByFile
   *  (which requires the originals to still be on disk). */
  tripGpsByTrip: Record<string, GpsPoint[]>;
  /** Library-wide bytes used + reclaimable, refreshed after every
   *  storage-changing action. `null` until the first refresh resolves. */
  librarySummary: LibraryStorageSummary | null;
  /** When true, TripList shows only trips whose ids are in
   *  `librarySummary.reclaimableTripIds`. Toggled by clicking the
   *  reclaimable count in the sidebar header. */
  reclaimableFilter: boolean;
  /** False until the first auto-scan (or archive-only merge) on app
   *  start has resolved. The sidebar trip list and welcome panel show
   *  a "Loading library…" placeholder while this is false so the user
   *  never sees the brief intermediate state where only archive-only
   *  trips have landed but the folder scan is still running. */
  libraryFirstLoadDone: boolean;
}

export interface PlaybackSlice {
  loadedTripId: string | null;
  activeSegmentId: string | null;
  isPlaying: boolean;
  /** Segment-local time in Original mode; file-time in tiered mode. */
  currentTime: number;
  // Browser playback-rate. 8x+ is handled by pre-rendered timelapse
  // files (selected via sourceMode) rather than <video>.playbackRate —
  // the browser's decoder stutters above 4x on multi-channel 4K.
  speed: 0.5 | 1 | 2 | 4;
  /** Playback source. "original" walks the segment stack as before.
   *  "8x" / "16x" / "60x" play a pre-rendered single-file-per-channel
   *  timelapse, with a speed curve mapping file-time ↔ concat-time. */
  sourceMode: "original" | "8x" | "16x" | "60x";
  /** The piecewise speed curve for the current (trip, tier), or null
   *  in Original mode. Loaded from `timelapse_jobs.speed_curve_json`
   *  when a tier is selected. */
  activeSpeedCurve: CurveSegment[] | null;
  /** Channel labels currently inside a coverage gap (the camera was off
   *  for this stretch of the trip). In tiered playback the SyncEngine
   *  holds that channel's `<video>` and `ChannelPanel` draws a black
   *  overlay. Empty in Original mode and for full-coverage channels. */
  gappedChannels: Record<string, boolean>;
  volume: number;
  muted: boolean;
  showDriftHud: boolean;
  /** One entry per slave channel; label is the channel's free-form label. */
  drift: { label: string; driftMs: number }[];
  /** Label of the currently-primary channel, or null if no segment is
   *  loaded yet. Any string label is valid ("Front", "Interior", "Channel A", etc.). */
  primaryChannel: string | null;
  /** Show a surround-view camera's four pictures around each other instead of
   *  one large. Ignored for other cameras. */
  surroundView: boolean;
}

export type ImportStatus =
  | "idle"
  | "discovering"
  | "confirming"
  | "running"
  | "paused_unknowns"
  | "complete"
  | "error";

export interface ImportSlice {
  importStatus: ImportStatus;
  importSources: ImportSource[];
  importPhase: ImportPhaseChange | null;
  importProgress: ImportProgress | null;
  importWarnings: ImportWarning[];
  importUnknowns: UnknownFile[];
  importResult: ImportResult | null;
  importError: string | null;
  importRootPath: string | null;

  setImportStatus: (s: ImportStatus) => void;
  setImportSources: (sources: ImportSource[]) => void;
  setImportPhase: (phase: ImportPhaseChange | null) => void;
  setImportProgress: (progress: ImportProgress | null) => void;
  addImportWarning: (w: ImportWarning) => void;
  setImportUnknowns: (files: UnknownFile[]) => void;
  setImportResult: (result: ImportResult | null) => void;
  setImportError: (e: string | null) => void;
  setImportRootPath: (path: string | null) => void;
  resetImport: () => void;
}

/** Active archive snapshot. `null` means no archive is currently open
 *  and the frontend should show the empty state. The store mirrors what
 *  the backend's `current_archive` command would return — refreshed
 *  after `openArchive` / `closeArchive` and on app mount. */
export interface CurrentArchive {
  root: string;
  label: string;
}

export interface AppState
  extends LibrarySlice,
    PlaybackSlice,
    ImportSlice,
    TagsSlice,
    ScanSlice,
    TimelapseSlice {
  status: AppStatus;
  error: string | null;
  videoPort: number | null;
  /** Which component fills the main pane right now. Reset to "player" on
   *  every new scan — loading a new folder should never strand the user
   *  on a stale issues list. */
  mainView: MainView;
  currentArchive: CurrentArchive | null;
  /** Set while the user's newly picked archive opens, to show the splash. */
  archiveSwitch: { name: string; phase: "opening" | "scanning" } | null;

  setStatus: (s: AppStatus) => void;
  setError: (e: string | null) => void;
  setVideoPort: (p: number | null) => void;
  setMainView: (v: MainView) => void;
  setCurrentArchive: (a: CurrentArchive | null) => void;
  setScanResult: (args: {
    trips: Trip[];
    errors: ScanError[];
  }) => void;
  /** Reflect files deleted from the Issues tab without re-running
   *  scan_folder: clears their scan errors, takes them out of their
   *  trips, and removes clips that have no files left. */
  applyDeletedFiles: (paths: string[]) => Promise<void>;
  /** Update the in-memory trips after the backend removed these clips.
   *  Those also in `tombstonedIds` stay with `isTombstone: true`, so the
   *  timeline renders a hatched gap. A trip left without clips is dropped,
   *  or becomes `archiveOnly` if it has timelapses. */
  removeSegmentsFromTrip: (
    tripId: string,
    segmentIds: string[],
    tombstonedIds?: string[],
  ) => void;
  /** Fetch archive-only trips from the DB and merge them into `trips`,
   *  sorted by startTime. Idempotent — re-running just refreshes the
   *  archive set without disturbing scanned trips. */
  mergeArchiveOnlyTrips: () => Promise<void>;
  /** Trash the original files of these clips, from any number of trips.
   *  Timelapses are never touched. `accepted` = the user agreed to lose
   *  Keep clips and footage without a complete timelapse; without it the
   *  backend refuses such a delete. Clips with a file that couldn't be
   *  trashed stay. */
  deleteClips: (
    segmentIds: string[],
    accepted: boolean,
  ) => Promise<DeleteOutcome>;
  /** Re-fetch the library storage summary (totals + reclaimable trip
   *  ids). Called after any action that changes segment or timelapse
   *  bytes on disk. Errors are swallowed — a stale total is better
   *  than a crashed sidebar. */
  refreshLibrarySummary: () => Promise<void>;
  /** Re-fetch a trip's persisted (trip-stitched) GPS into
   *  `tripGpsByTrip`. Called after a rebuild so the map + speed graph
   *  populate without the user having to close and reopen the trip
   *  (the encoder persists fresh GPS during the rebuild). */
  refreshTripGps: (tripId: string) => Promise<void>;
  /** Toggle the reclaimable-only filter in the sidebar trip list. */
  setReclaimableFilter: (enabled: boolean) => void;

  /** IDs of trips the user has multi-selected in the sidebar via
   *  Ctrl/Cmd-click (toggle one) or Shift-click (range). Session-scoped —
   *  not persisted to disk. Drives the selection toolbar's group actions
   *  (merge, bulk delete). Cleared after a successful group action, on
   *  explicit "Clear". Opening a trip keeps it, so ticked trips can be
   *  watched before acting on them. */
  selectedTripIds: Set<string>;
  /** Anchor row for Shift-click range selection in the trip list. */
  tripSelectionAnchorId: string | null;
  /** Toggle a trip's membership in the multi-selection. Pass
   *  `range:true` with the current visible `order` (trip ids top-to-bottom)
   *  to select the span from `tripSelectionAnchorId` through `tripId`
   *  inclusive. Range always *adds* — never deselects. */
  toggleTripSelection: (
    tripId: string,
    options?: { range?: boolean; order?: string[] },
  ) => void;
  clearTripSelection: () => void;
  /** Trash the original files of these trips, keeping their timelapses.
   *  Trips that worked are dropped from the selection; the rest stay
   *  ticked so the user can retry. */
  deleteOriginalsForTrips: (
    tripIds: string[],
    accepted: boolean,
  ) => Promise<DeleteOutcome>;
  /** Trash these trips' originals AND timelapses and remove them from the
   *  library. The only action that ever deletes a timelapse. */
  deleteTripsCompletely: (
    tripIds: string[],
    accepted: boolean,
  ) => Promise<DeleteOutcome>;
  /** Trips with files the last delete couldn't move to the trash, and why. */
  undeleted: Record<string, string>;
  /** Manage tab state. Lives here so that watching a clip and coming back
   *  doesn't lose the filters or ticks. */
  manage: ManageState;
  setManage: (patch: Partial<ManageState>) => void;
  /** Read-only assessment of what's possible for the selected trips'
   *  existing timelapse outputs. Returns null when nothing is selected
   *  or only one is selected (need 2+ for a merge). */
  assessMergeMarked: () => Promise<TimelapseMergeAssessment | null>;
  /** Perform the merge. Returns the backend report. The primary is
   *  chosen as the earliest-starting selected trip (its segments come
   *  first in the merged timeline). On success, the in-memory trip
   *  list is rewritten to reflect the merge and `selectedTripIds` is
   *  cleared. */
  mergeMarkedTrips: (strategy: TimelapseMergeStrategy) => Promise<MergeReport>;

  /** Whether the timeline is in multi-select mode. While on, segment
   *  clicks toggle selection instead of seeking. */
  selectionMode: boolean;
  /** IDs of segments currently selected in selection mode. */
  selectedSegmentIds: Set<string>;
  /** Last individually-clicked segment, used as the anchor for
   *  shift-click range selection. */
  selectionAnchorId: string | null;
  enterSelectionMode: () => void;
  exitSelectionMode: () => void;
  /** Toggle one segment's membership in the selection. Pass `range:true`
   *  to shift-click select from `selectionAnchorId` through `segmentId`
   *  using the in-memory order of the currently loaded trip. */
  toggleSegmentSelection: (
    segmentId: string,
    options?: { range?: boolean },
  ) => void;
  selectTrip: (tripId: string | null) => void;
  setActiveSegmentId: (id: string | null) => void;
  setCurrentTime: (t: number) => void;
  setIsPlaying: (p: boolean) => void;
  setSpeed: (s: PlaybackSlice["speed"]) => void;
  setDrift: (d: { label: string; driftMs: number }[]) => void;
  toggleDriftHud: () => void;
  setPrimaryChannel: (label: string | null) => void;
  setSurroundView: (on: boolean) => void;
  /** Switch the playback source. Pass `mode="original"` with a null
   *  curve to go back to the segment-walking stack. Passing a tier
   *  (`"8x"/"16x"/"60x"`) requires the caller to have already loaded
   *  the trip's speed curve for that tier. */
  setSourceMode: (
    mode: PlaybackSlice["sourceMode"],
    curve: CurveSegment[] | null,
  ) => void;
  /** Mark/unmark a channel as currently gapped (SyncEngine drives this). */
  setChannelGapped: (label: string, gapped: boolean) => void;
}

/** Every camera's file for each clip; the backend only knows the main one.
 *  `only` limits it to those clips. */
function pathsBySegment(
  trips: Trip[],
  only: Set<string> | null,
): Record<string, string[]> {
  const paths: Record<string, string[]> = {};
  for (const seg of trips.flatMap((t) => t.segments)) {
    if (only && !only.has(seg.id)) continue;
    paths[seg.id] = seg.channels.map((c) => c.filePath).filter(Boolean);
  }
  return paths;
}

/** A clip that lost only some of its cameras stays, without the ones that
 *  are gone. */
function forgetTrashedFiles(
  paths: Record<string, string[]>,
  failures: DeleteFailure[],
) {
  if (failures.length === 0) return;
  const failed = new Set(failures.map((f) => f.path));
  const gone = Object.values(paths)
    .flat()
    .filter((p) => !failed.has(p));
  useStore.setState((s) => ({ trips: dropDeletedFiles(s.trips, gone).trips }));
}

function noteUndeleted(tripId: string, failures: DeleteFailure[]) {
  useStore.setState((s) => {
    const { [tripId]: _, ...undeleted } = s.undeleted;
    if (failures.length > 0) {
      undeleted[tripId] =
        `${failures.length} file${failures.length === 1 ? "" : "s"} couldn't be moved to the trash: ${failures[0].message}`;
    }
    return { undeleted };
  });
}

/** Take a fully deleted trip off the screen and open its neighbour. */
function dropTrip(tripId: string) {
  useStore.setState((s) => {
    const idx = s.trips.findIndex((t) => t.id === tripId);
    if (idx < 0) return {};
    const trips = s.trips.filter((t) => t.id !== tripId);
    const selectedTripId =
      s.selectedTripId === tripId
        ? (trips[idx]?.id ?? trips[idx - 1]?.id ?? null)
        : s.selectedTripId;
    return {
      trips,
      selectedTripId,
      loadedTripId: s.loadedTripId === tripId ? selectedTripId : s.loadedTripId,
      timelapseJobs: s.timelapseJobs.filter((j) => j.tripId !== tripId),
    };
  });
}

/** Delete trips one after the other, since each delete rewrites the trip
 *  list. A trip that fails doesn't stop the others. */
async function deleteEach(
  tripIds: string[],
  run: (trip: Trip) => Promise<DeleteFailure[]>,
): Promise<DeleteOutcome> {
  const failures: DeleteFailure[] = [];
  for (const tripId of tripIds) {
    const trip = useStore.getState().trips.find((t) => t.id === tripId);
    if (!trip) continue;
    let failed: DeleteFailure[];
    try {
      failed = await run(trip);
      noteUndeleted(tripId, failed);
    } catch (e) {
      // Refused before anything was touched.
      const message = e instanceof Error ? e.message : String(e);
      failed = [{ path: "", message }];
    }
    failures.push(...failed);
    if (failed.length === 0) {
      useStore.setState((s) => ({
        selectedTripIds: new Set(
          [...s.selectedTripIds].filter((id) => id !== tripId),
        ),
      }));
    }
  }
  return { failures };
}

export const useStore = create<AppState>((set) => ({
  trips: [],
  selectedTripId: null,
  scanErrors: [],
  gpsByFile: {},
  gpsProgress: null,
  speedUnit: "mph",
  tripGpsByTrip: {},
  librarySummary: null,
  reclaimableFilter: false,
  libraryFirstLoadDone: false,
  selectedTripIds: new Set<string>(),
  tripSelectionAnchorId: null,
  undeleted: {},
  manage: {
    filter: NO_FILTER,
    sort: { key: "start", descending: true },
    expanded: new Set<string>(),
    clipIds: new Set<string>(),
  },

  loadedTripId: null,
  activeSegmentId: null,
  isPlaying: false,
  currentTime: 0,
  speed: 1,
  volume: 1,
  muted: false,
  showDriftHud: false,
  drift: [],
  // Primary channel is null until a segment is loaded; VideoGrid initializes
  // it to channels[0].label (the canonical master) on first render.
  primaryChannel: null,
  surroundView: true,
  sourceMode: "original",
  activeSpeedCurve: null,
  gappedChannels: {},

  importStatus: "idle",
  importSources: [],
  importPhase: null,
  importProgress: null,
  importWarnings: [],
  importUnknowns: [],
  importResult: null,
  importError: null,
  importRootPath: null,

  tagsBySegmentId: {},
  tagsByTripId: {},
  tagsLoadingTripId: null,
  tripTagCounts: {},
  userApplicableTags: [],
  places: [],
  placesById: {},

  scanRunning: false,
  scanStartTotal: 0,
  scanStartMs: null,
  scanProgress: null,
  scanLastResult: null,
  scanCoverage: [],

  timelapseRunning: false,
  timelapseScanning: false,
  timelapseGpuFellBack: false,
  timelapseGpuWaiting: false,
  timelapseProgress: null,
  timelapseLastResult: null,
  timelapseRunScope: null,
  timelapseStartMs: null,
  timelapseJobs: [],
  orphanTimelapseCount: 0,
  ffmpegPath: null,
  ffmpegCapabilities: null,

  selectionMode: false,
  selectedSegmentIds: new Set<string>(),
  selectionAnchorId: null,

  status: "idle",
  error: null,
  videoPort: null,
  mainView: "player",
  currentArchive: null,
  archiveSwitch: null,

  setImportStatus: (importStatus) => set({ importStatus }),
  setImportSources: (importSources) => set({ importSources }),
  setImportPhase: (importPhase) => set({ importPhase }),
  setImportProgress: (importProgress) => set({ importProgress }),
  addImportWarning: (w) =>
    set((s) => ({ importWarnings: [...s.importWarnings, w] })),
  setImportUnknowns: (importUnknowns) =>
    set({ importUnknowns, importStatus: "paused_unknowns" }),
  setImportResult: (importResult) =>
    set({ importResult, importStatus: importResult ? "complete" : "idle" }),
  setImportError: (importError) =>
    set({ importError, importStatus: importError ? "error" : "idle" }),
  setImportRootPath: (importRootPath) => set({ importRootPath }),
  resetImport: () =>
    set({
      importStatus: "idle",
      importSources: [],
      importPhase: null,
      importProgress: null,
      importWarnings: [],
      importUnknowns: [],
      importResult: null,
      importError: null,
      importRootPath: null,
    }),

  setStatus: (status) => set({ status }),
  setError: (error) =>
    set({
      error,
      status: error ? "error" : "idle",
      // Unstick the "Loading library…" placeholder so the user sees
      // the error / empty state instead of an indefinite spinner.
      ...(error ? { libraryFirstLoadDone: true } : {}),
    }),
  setVideoPort: (videoPort) => set({ videoPort }),
  setMainView: (mainView) => set({ mainView }),
  setCurrentArchive: (currentArchive) => set({ currentArchive }),
  setScanResult: ({ trips, errors }) => {
    set({
      trips,
      scanErrors: errors,
      status: "ready",
      selectedTripId: trips[trips.length - 1]?.id ?? null,
      mainView: "player",
    });
    // Fresh folder scan means tags may have been GC'd or the trip set
    // changed — reload aggregate counts so sidebar badges stay honest.
    void useStore.getState().refreshTripTagCounts();
    // Merge archive-only trips (segments gone, timelapse remains) into
    // the trip list. Done after the scan-result set so the user sees
    // their freshly-scanned trips immediately, with archive-only ones
    // sliding in once the DB query returns. Sorted by startTime so they
    // interleave correctly. Flip `libraryFirstLoadDone` only after the
    // merge resolves — otherwise the sidebar briefly shows "No trips
    // loaded" between setScanResult (which clears the placeholder)
    // and mergeArchiveOnlyTrips landing the archive-only entries.
    void useStore
      .getState()
      .mergeArchiveOnlyTrips()
      .finally(() => useStore.setState({ libraryFirstLoadDone: true }));
    // Sizes change on every scan (new segments, vanished segments,
    // backfilled sizes from migration 0009) — refresh the header
    // summary so "X GB used / Y GB reclaimable" stays honest.
    void useStore.getState().refreshLibrarySummary();
  },
  applyDeletedFiles: async (paths) => {
    const drop = new Set(paths);
    const { trips, emptied } = dropDeletedFiles(
      useStore.getState().trips,
      paths,
    );
    set((s) => ({
      trips,
      scanErrors: s.scanErrors.filter((e) => !drop.has(e.path)),
    }));
    if (emptied.length === 0) {
      void useStore.getState().refreshLibrarySummary();
      return;
    }
    // The database goes first: removeSegmentsFromTrip re-reads it. If this
    // fails, the next scan clears the rows, so still update the screen.
    try {
      await forgetDeletedSegments(emptied.flatMap((e) => e.segmentIds));
    } catch (e) {
      console.error("forgetDeletedSegments failed", e);
    }
    for (const { tripId, segmentIds } of emptied) {
      useStore.getState().removeSegmentsFromTrip(tripId, segmentIds);
    }
    void useStore.getState().refreshTripTagCounts();
  },
  removeSegmentsFromTrip: (tripId, segmentIds, tombstonedIds) => {
    // Schedule a backend reconcile right after the synchronous local
    // update. The local rule (keep trip if `timelapseJobs` has any row
    // for it) is correct only when the frontend's job cache is in
    // sync; the merge is the source of truth and re-adds the trip as
    // archive-only if the user hasn't visited the Timelapse view yet.
    const reconcile = () => {
      void useStore.getState().mergeArchiveOnlyTrips();
      // Originals just got trashed → reclaimable bytes drop, total
      // bytes drop. Refresh the header summary alongside the reconcile.
      void useStore.getState().refreshLibrarySummary();
    };
    setTimeout(reconcile, 0);
    const tombstoneSet = new Set(tombstonedIds ?? []);
    set((s) => {
      const tripIdx = s.trips.findIndex((t) => t.id === tripId);
      if (tripIdx < 0) return {};
      const trip = s.trips[tripIdx];
      const opSet = new Set(segmentIds);
      // Build the next segment list:
      //  - tombstoned IDs stay in place but get `isTombstone: true`
      //    and an empty channels array (the originals are gone).
      //  - other operated-on IDs get spliced (hard-deleted upstream).
      //  - untouched segments pass through.
      const nextSegments = trip.segments
        .map((seg) => {
          if (!opSet.has(seg.id)) return seg;
          if (tombstoneSet.has(seg.id)) {
            return {
              ...seg,
              channels: [],
              isTombstone: true,
              sizeBytes: null,
            };
          }
          return null;
        })
        .filter((seg): seg is (typeof trip.segments)[number] => seg !== null);
      const survivingNonTombstone = nextSegments.filter((seg) => !seg.isTombstone);
      const nextTrips = [...s.trips];
      if (survivingNonTombstone.length === 0) {
        // No real segments left. Backend has hard-deleted any tombstones
        // it just created (so the trip can flip cleanly to archive-only).
        // If there's a timelapse archive, keep the trip in place with
        // empty segments + archiveOnly; otherwise drop it entirely.
        const hasArchive = s.timelapseJobs.some((j) => j.tripId === tripId);
        if (hasArchive) {
          nextTrips[tripIdx] = {
            ...trip,
            segments: [],
            archiveOnly: true,
          };
          return { trips: nextTrips };
        }
        nextTrips.splice(tripIdx, 1);
        let nextSelected: string | null = s.selectedTripId;
        if (s.selectedTripId === tripId) {
          nextSelected =
            nextTrips[tripIdx]?.id ?? nextTrips[tripIdx - 1]?.id ?? null;
        }
        return {
          trips: nextTrips,
          selectedTripId: nextSelected,
          loadedTripId:
            s.loadedTripId === tripId ? nextSelected : s.loadedTripId,
        };
      }
      // Mix of survivors + (possibly) tombstones. Trip stays as a
      // normal trip; the timeline will render hatched gaps for the
      // tombstones based on `isTombstone`.
      nextTrips[tripIdx] = { ...trip, segments: nextSegments };
      return { trips: nextTrips };
    });
  },
  deleteClips: async (segmentIds, accepted) => {
    const wanted = new Set(segmentIds);
    const trips = useStore
      .getState()
      .trips.filter((t) => t.segments.some((seg) => wanted.has(seg.id)));
    const paths = pathsBySegment(trips, wanted);
    const report = await ipcDeleteSegmentsToTrash(segmentIds, paths, accepted);
    forgetTrashedFiles(paths, report.failures);
    const removed = new Set(report.removedSegmentIds);
    const failedPaths = new Map(report.failures.map((f) => [f.path, f]));
    for (const trip of trips) {
      const ids = trip.segments.filter((x) => wanted.has(x.id)).map((x) => x.id);
      const gone = ids.filter((id) => removed.has(id));
      if (gone.length > 0) {
        useStore
          .getState()
          .removeSegmentsFromTrip(trip.id, gone, report.tombstonedSegmentIds);
      }
      noteUndeleted(
        trip.id,
        ids.flatMap((id) =>
          (paths[id] ?? []).flatMap((p) => failedPaths.get(p) ?? []),
        ),
      );
    }
    void useStore.getState().refreshTripTagCounts();
    const { selectedTripId, refreshTripTags } = useStore.getState();
    if (selectedTripId) void refreshTripTags(selectedTripId);
    return { failures: report.failures };
  },
  mergeArchiveOnlyTrips: async () => {
    try {
      const archive = await listArchiveOnlyTrips();
      if (archive.length === 0) {
        // Still drop any stale archive-only entries that are no longer
        // backed by a row in the DB (e.g. after Delete trip…).
        useStore.setState((s) => {
          const stripped = s.trips.filter((t) => !t.archiveOnly);
          return stripped.length === s.trips.length ? {} : { trips: stripped };
        });
        return;
      }
      useStore.setState((s) => {
        // Drop any existing archive-only trips, then merge the fresh
        // set in. Trips that the scan returned (with segments) take
        // precedence — never overwrite a scanned trip with an
        // archive-only entry of the same id.
        const scanned = s.trips.filter((t) => !t.archiveOnly);
        const scannedIds = new Set(scanned.map((t) => t.id));
        const merged = [
          ...scanned,
          ...archive.filter((t) => !scannedIds.has(t.id)),
        ];
        merged.sort((a, b) => a.startTime.localeCompare(b.startTime));
        return { trips: merged };
      });
    } catch (e) {
      console.error("mergeArchiveOnlyTrips failed", e);
    }
  },

  toggleTripSelection: (tripId, options) =>
    useStore.setState((s) => {
      const next = new Set(s.selectedTripIds);
      if (options?.range && options.order) {
        // Shift-click range, in the *visible* order passed by the list.
        // Always adds, never deselects, so a stray shift-click can't wipe
        // an existing selection. The open trip stands in for the anchor
        // until a row has been clicked (e.g. right after launch).
        const range = selectionRange(
          options.order,
          [s.tripSelectionAnchorId, s.selectedTripId],
          tripId,
        );
        for (const id of range) next.add(id);
        return { selectedTripIds: next, tripSelectionAnchorId: tripId };
      }
      // Plain toggle (checkbox or Ctrl/Cmd-click): flip this one, set it as the new
      // anchor for any subsequent shift-click range.
      if (next.has(tripId)) next.delete(tripId);
      else next.add(tripId);
      return { selectedTripIds: next, tripSelectionAnchorId: tripId };
    }),

  clearTripSelection: () =>
    useStore.setState({
      selectedTripIds: new Set<string>(),
      tripSelectionAnchorId: null,
    }),

  deleteOriginalsForTrips: (tripIds, accepted) =>
    deleteEach(tripIds, async (trip): Promise<DeleteFailure[]> => {
      const { failures } = await useStore.getState().deleteClips(
        trip.segments.map((seg) => seg.id),
        accepted,
      );
      return failures;
    }),

  deleteTripsCompletely: async (tripIds, accepted) => {
    const outcome = await deleteEach(tripIds, async (trip) => {
      const paths = pathsBySegment([trip], null);
      const report = await ipcDeleteTrip(trip.id, paths, accepted);
      if (report.tripRemoved) {
        dropTrip(trip.id);
      } else {
        // Some files are still on disk, so what they belong to stays.
        // Jobs first: removeSegmentsFromTrip uses them to decide whether
        // the trip lives on as timelapse-only.
        forgetTrashedFiles(paths, report.failures);
        await useStore.getState().refreshTimelapseJobs();
        useStore
          .getState()
          .removeSegmentsFromTrip(trip.id, report.removedSegmentIds);
      }
      return report.failures;
    });
    void useStore.getState().refreshLibrarySummary();
    void useStore.getState().refreshTripTagCounts();
    return outcome;
  },

  assessMergeMarked: async () => {
    const state = useStore.getState();
    if (state.selectedTripIds.size < 2) return null;
    // Earliest-start wins — the resulting merged trip's UUID matches
    // the natural earliest trip's, so its segments come first in any
    // chronological view and the player resumes there naturally.
    const marked: Trip[] = state.trips.filter((t) =>
      state.selectedTripIds.has(t.id),
    );
    marked.sort((a, b) => a.startTime.localeCompare(b.startTime));
    const primaryId = marked[0]?.id;
    const absorbedIds = marked.slice(1).map((t) => t.id);
    if (!primaryId || absorbedIds.length === 0) return null;
    return ipcAssessTripMerge(primaryId, absorbedIds);
  },

  mergeMarkedTrips: async (strategy) => {
    const state = useStore.getState();
    if (state.selectedTripIds.size < 2) {
      throw new Error("Need at least 2 trips selected to merge");
    }
    const marked: Trip[] = state.trips.filter((t) =>
      state.selectedTripIds.has(t.id),
    );
    marked.sort((a, b) => a.startTime.localeCompare(b.startTime));
    const primaryId = marked[0].id;
    const absorbedIds = new Set(marked.slice(1).map((t) => t.id));
    const report = await ipcMergeTrips(
      primaryId,
      Array.from(absorbedIds),
      strategy,
    );

    // Local update: fold absorbed segments into primary, drop absorbed
    // trip rows. The backend has already done this in the DB; we
    // mirror it locally so the UI updates without a full rescan.
    useStore.setState((s) => {
      const nextTrips: Trip[] = [];
      let mergedTrip: Trip | undefined;
      for (const t of s.trips) {
        if (t.id === primaryId) {
          mergedTrip = { ...t };
          nextTrips.push(mergedTrip);
        } else if (!absorbedIds.has(t.id)) {
          nextTrips.push(t);
        }
        // Absorbed trips are dropped; their segments fold below.
      }
      if (mergedTrip) {
        const allSegs = [
          ...mergedTrip.segments,
          ...marked.slice(1).flatMap((t) => t.segments),
        ];
        allSegs.sort((a, b) => a.startTime.localeCompare(b.startTime));
        mergedTrip.segments = allSegs;
        if (allSegs.length > 0) {
          mergedTrip.startTime = allSegs[0].startTime;
          const last = allSegs[allSegs.length - 1];
          const lastEnd =
            new Date(last.startTime).getTime() + (last.durationS ?? 0) * 1000;
          mergedTrip.endTime = new Date(lastEnd).toISOString();
        }
        mergedTrip.archiveOnly = allSegs.length === 0;
      }
      // Drop timelapse jobs for absorbed trips — backend either
      // deleted them or rewrote them under primary's trip_id.
      const nextJobs = s.timelapseJobs.filter(
        (j) => !absorbedIds.has(j.tripId),
      );
      const nextSelected =
        s.selectedTripId && absorbedIds.has(s.selectedTripId)
          ? primaryId
          : s.selectedTripId;
      const nextLoaded =
        s.loadedTripId && absorbedIds.has(s.loadedTripId)
          ? primaryId
          : s.loadedTripId;
      return {
        trips: nextTrips,
        selectedTripIds: new Set<string>(),
        tripSelectionAnchorId: null,
        timelapseJobs: nextJobs,
        selectedTripId: nextSelected,
        loadedTripId: nextLoaded,
      };
    });

    // Refresh timelapse jobs from DB to pick up any concat-produced
    // primary rows the local update doesn't know about.
    void useStore.getState().refreshTimelapseJobs();
    return report;
  },

  enterSelectionMode: () =>
    set({
      selectionMode: true,
      selectedSegmentIds: new Set<string>(),
      selectionAnchorId: null,
      // Pause playback so the user isn't fighting auto-advance while
      // building a selection.
      isPlaying: false,
    }),
  exitSelectionMode: () =>
    set({
      selectionMode: false,
      selectedSegmentIds: new Set<string>(),
      selectionAnchorId: null,
    }),
  toggleSegmentSelection: (segmentId, options) =>
    set((s) => {
      const next = new Set(s.selectedSegmentIds);
      if (options?.range && s.selectionAnchorId) {
        // Shift-click range: take every segment between anchor and the
        // clicked one (inclusive) in the loaded trip's order. Always
        // *adds* — never deselects — so a careless shift-click can't
        // wipe the prior selection.
        const trip = s.trips.find((t) => t.id === s.loadedTripId);
        if (trip) {
          const anchorIdx = trip.segments.findIndex(
            (seg) => seg.id === s.selectionAnchorId,
          );
          const clickedIdx = trip.segments.findIndex(
            (seg) => seg.id === segmentId,
          );
          if (anchorIdx >= 0 && clickedIdx >= 0) {
            const lo = Math.min(anchorIdx, clickedIdx);
            const hi = Math.max(anchorIdx, clickedIdx);
            for (let i = lo; i <= hi; i++) {
              next.add(trip.segments[i].id);
            }
            return {
              selectedSegmentIds: next,
              selectionAnchorId: segmentId,
            };
          }
        }
      }
      // Plain click: toggle this one segment, set as new anchor.
      if (next.has(segmentId)) next.delete(segmentId);
      else next.add(segmentId);
      return {
        selectedSegmentIds: next,
        selectionAnchorId: segmentId,
      };
    }),
  selectTrip: (tripId) => {
    set({
      selectedTripId: tripId,
      loadedTripId: tripId,
      activeSegmentId: null,
      currentTime: 0,
      isPlaying: false,
      // Reset to null; VideoGrid will set it to the new segment's master.
      primaryChannel: null,
      // Trip change always returns to Original source. Each trip has
      // its own speed curves (different tiers, different event windows).
      sourceMode: "original",
      activeSpeedCurve: null,
      gappedChannels: {},
      // Picking a trip implies the user wants to watch it — bail out of
      // the issues view if they were reading it.
      mainView: "player",
      // Selections are scoped to a single trip; abandon when navigating
      // away so the user can't accidentally delete cross-trip.
      selectionMode: false,
      selectedSegmentIds: new Set<string>(),
      selectionAnchorId: null,
    });
    if (tripId) {
      void useStore.getState().refreshTripTags(tripId);
    } else {
      useStore.getState().clearTags();
    }
  },
  setActiveSegmentId: (activeSegmentId) =>
    set({
      activeSegmentId,
      currentTime: 0,
      isPlaying: false,
      primaryChannel: null,
      gappedChannels: {},
      mainView: "player",
    }),
  setCurrentTime: (currentTime) => set({ currentTime }),
  setIsPlaying: (isPlaying) => set({ isPlaying }),
  setSpeed: (speed) => set({ speed }),
  setDrift: (drift) => set({ drift }),
  toggleDriftHud: () => set((s) => ({ showDriftHud: !s.showDriftHud })),
  setPrimaryChannel: (primaryChannel) => set({ primaryChannel }),
  setSurroundView: (surroundView) => set({ surroundView }),
  /** Switch between Original and a pre-rendered tier. The caller is
   *  responsible for converting the current playback position into
   *  the new mode's time axis *before* calling this — that extra
   *  trip-time/seek choreography lives in the SourceControls UI and
   *  in PlayerShell's seekTripTime helper. This action just swaps
   *  the flags atomically. */
  setSourceMode: (sourceMode, activeSpeedCurve) =>
    // Switching source axis invalidates any gap overlays — the engine
    // rebuilds and re-derives them for the new lineup.
    set({ sourceMode, activeSpeedCurve, gappedChannels: {} }),

  setChannelGapped: (label, gapped) =>
    set((s) => {
      if (!!s.gappedChannels[label] === gapped) return s; // no-op, avoid churn
      return { gappedChannels: { ...s.gappedChannels, [label]: gapped } };
    }),

  refreshTripTags: async (tripId) => {
    set({ tagsLoadingTripId: tripId });
    try {
      const tags = await getTagsForTrip(tripId);
      const tripTags: Tag[] = [];
      const bySegment: Record<string, Tag[]> = {};
      for (const tag of tags) {
        if (tag.segmentId) {
          (bySegment[tag.segmentId] ??= []).push(tag);
        } else if (tag.tripId) {
          tripTags.push(tag);
        }
      }
      set({
        tagsBySegmentId: bySegment,
        tagsByTripId: { [tripId]: tripTags },
        tagsLoadingTripId: null,
      });
    } catch (e) {
      console.error("refreshTripTags failed", e);
      set({ tagsLoadingTripId: null });
    }
  },
  refreshTripTagCounts: async () => {
    try {
      const counts = await getTagCountsByTrip();
      set({ tripTagCounts: counts });
    } catch (e) {
      console.error("refreshTripTagCounts failed", e);
    }
  },
  loadUserApplicableTags: async () => {
    try {
      const tags = await listUserApplicableTags();
      set({ userApplicableTags: tags });
    } catch (e) {
      console.error("loadUserApplicableTags failed", e);
    }
  },
  refreshPlaces: async () => {
    try {
      const places = await listPlaces();
      const placesById: Record<number, (typeof places)[number]> = {};
      for (const p of places) placesById[p.id] = p;
      set({ places, placesById });
    } catch (e) {
      console.error("refreshPlaces failed", e);
    }
  },

  startAnalysisScan: async (scanIds, scope, tripIds) => {
    set({
      scanRunning: true,
      scanStartTotal: 0,
      scanProgress: null,
      scanLastResult: null,
    });
    try {
      await ipcStartScan(scanIds, scope, tripIds ?? null);
    } catch (e) {
      console.error("startAnalysisScan failed", e);
      set({ scanRunning: false });
      throw e;
    }
  },
  cancelAnalysisScan: async () => {
    await ipcCancelScan();
  },
  refreshScanCoverage: async () => {
    try {
      const coverage = await ipcListScanCoverage();
      set({ scanCoverage: coverage });
    } catch (e) {
      console.error("refreshScanCoverage failed", e);
    }
  },

  refreshTimelapseSettings: async () => {
    try {
      const s = await ipcGetTimelapseSettings();
      set({
        ffmpegPath: s.ffmpegPath,
        ffmpegCapabilities: s.capabilities,
      });
    } catch (e) {
      console.error("refreshTimelapseSettings failed", e);
    }
  },
  refreshTimelapseJobs: async () => {
    try {
      const jobs = await ipcListTimelapseJobs();
      set({ timelapseJobs: jobs });
      // Job completions push timelapse_bytes up and may flip a trip
      // into the reclaimable set — refresh totals together.
      void useStore.getState().refreshLibrarySummary();
      // Rebuilds and merges can create orphan files (old trip_id
      // filenames left over). Keep the Prune badge accurate without
      // requiring the user to visit the Timelapse tab.
      void useStore.getState().refreshOrphanCount();
    } catch (e) {
      console.error("refreshTimelapseJobs failed", e);
    }
  },
  refreshTripGps: async (tripId) => {
    try {
      const archived = await ipcLoadTripGps(tripId);
      // Set unconditionally (even when empty) so a rebuild that produced
      // GPS replaces a stale/empty entry, and a trip with genuinely no
      // GPS falls back correctly to the per-file pool.
      set((s) => ({
        tripGpsByTrip: { ...s.tripGpsByTrip, [tripId]: archived },
      }));
    } catch (e) {
      console.error("refreshTripGps failed", e);
    }
  },
  refreshOrphanCount: async () => {
    try {
      const n = await ipcCountOrphanTimelapseFiles();
      set({ orphanTimelapseCount: n });
    } catch (e) {
      console.error("refreshOrphanCount failed", e);
    }
  },
  refreshLibrarySummary: async () => {
    try {
      const summary = await ipcGetLibraryStorageSummary();
      set({ librarySummary: summary });
    } catch (e) {
      console.error("refreshLibrarySummary failed", e);
    }
  },
  setReclaimableFilter: (reclaimableFilter) => set({ reclaimableFilter }),
  setManage: (patch) => set((s) => ({ manage: { ...s.manage, ...patch } })),
  startTimelapseRun: async (args) => {
    // Optimistically flip both flags so the Progress card renders the
    // "Scanning library…" indicator instantly. The backend's
    // `timelapse:scanning` events still gate it authoritatively
    // (false when scan finishes, before the encode loop emits start);
    // this just removes the brief blank-progress flash between the
    // click and the first event landing over IPC.
    set({
      timelapseRunning: true,
      timelapseScanning: true,
      timelapseGpuFellBack: false,
      timelapseProgress: null,
      timelapseLastResult: null,
      timelapseRunScope: args.scope,
    });
    try {
      const { gpuFellBack } = await ipcStartTimelapse(args);
      set({ timelapseGpuFellBack: gpuFellBack });
      void useStore.getState().refreshTimelapseSettings();
    } catch (e) {
      console.error("startTimelapseRun failed", e);
      set({ timelapseRunning: false, timelapseScanning: false });
      throw e;
    }
  },
  cancelTimelapseRun: async () => {
    await ipcCancelTimelapse();
  },

  clearTags: () =>
    set({
      tagsBySegmentId: {},
      tagsByTripId: {},
      tagsLoadingTripId: null,
      tripTagCounts: {},
    }),
  // places are NOT cleared here — they're library-wide, not per-trip.
}));
