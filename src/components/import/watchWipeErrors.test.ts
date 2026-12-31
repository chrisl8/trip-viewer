import { beforeEach, describe, expect, it, vi } from "vitest";
import type { WipeError } from "../../types/import";
import { onImportComplete, onWipeError, pendingWipeError } from "../../ipc/importer";
import { watchWipeErrors } from "./watchWipeErrors";

// Replace Tauri IPC so the subscription logic can run without the desktop app.
vi.mock("../../ipc/importer", () => ({
  onImportComplete: vi.fn(),
  onWipeError: vi.fn(),
  pendingWipeError: vi.fn(),
}));

const first: WipeError = {
  id: 1, path: "/card/a.MP4", error: "Permission denied", sourceLabel: "SD card",
};
const second: WipeError = { ...first, id: 2, path: "/card/b.MP4" };

// Let all queued promise callbacks settle before checking the result.
async function settle() {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("watchWipeErrors", () => {
  let emit: (prompt: WipeError) => void;
  let complete: () => void;
  const stopFirst = vi.fn<() => void>();
  const stopComplete = vi.fn<() => void>();

  beforeEach(() => {
    vi.resetAllMocks();
    // Capture callbacks to simulate events from the import worker.
    vi.mocked(onWipeError).mockImplementation(async (cb) => {
      emit = cb;
      return () => { stopFirst(); };
    });
    vi.mocked(onImportComplete).mockImplementation(async (cb) => {
      complete = () => cb({ sources: [], logPath: null });
      return () => { stopComplete(); };
    });
    vi.mocked(pendingWipeError).mockResolvedValue(null);
  });

  it("restores a pending prompt, shows new errors and clears on completion", async () => {
    vi.mocked(pendingWipeError).mockResolvedValue(first);
    const changed = vi.fn();
    const stop = watchWipeErrors(changed);
    await settle();
    expect(changed).toHaveBeenLastCalledWith(first);

    emit(second);
    expect(changed).toHaveBeenLastCalledWith(second);
    complete();
    expect(changed).toHaveBeenLastCalledWith(null);

    stop();
    await settle();
    expect(stopFirst).toHaveBeenCalledTimes(1);
    expect(stopComplete).toHaveBeenCalledTimes(1);
  });

  it("doesn't replace a newer event with an outdated pending snapshot", async () => {
    let finish!: (prompt: WipeError | null) => void;
    vi.mocked(pendingWipeError).mockImplementation(
      () => new Promise((resolve) => { finish = resolve; }),
    );
    const changed = vi.fn();
    const stop = watchWipeErrors(changed);
    await settle();
    emit(second);
    finish(first);
    await settle();
    expect(changed.mock.calls).toEqual([[second]]);
    stop();
  });

  it("cleans up and ignores events when unmounted before registration finishes", async () => {
    const changed = vi.fn();
    const stop = watchWipeErrors(changed);
    stop();
    await settle();
    emit(first);
    expect(changed).not.toHaveBeenCalled();
    expect(pendingWipeError).not.toHaveBeenCalled();
    expect(stopFirst).toHaveBeenCalledTimes(1);
    expect(stopComplete).toHaveBeenCalledTimes(1);
  });
});
