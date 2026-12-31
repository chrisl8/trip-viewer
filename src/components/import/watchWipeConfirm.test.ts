import { beforeEach, describe, expect, it, vi } from "vitest";
import type { WipeConfirmRequest } from "../../types/import";
import { onImportComplete, onWipeConfirm, pendingWipeConfirm } from "../../ipc/importer";
import { watchWipeConfirm } from "./watchWipeConfirm";

// Replace Tauri IPC so the subscription logic can run without the desktop app.
vi.mock("../../ipc/importer", () => ({
  onImportComplete: vi.fn(),
  onWipeConfirm: vi.fn(),
  pendingWipeConfirm: vi.fn(),
}));

const first: WipeConfirmRequest = {
  id: 1, sourceLabel: "SD card", sourcePath: "/card", filesStaged: 2, bytesStaged: 8,
};
const second: WipeConfirmRequest = { ...first, id: 2, sourcePath: "/other-card" };

// Let all queued promise callbacks settle before checking the result.
async function settle() {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("watchWipeConfirm", () => {
  let emit: (prompt: WipeConfirmRequest) => void;
  let complete: () => void;
  const stopFirst = vi.fn<() => void>();
  const stopComplete = vi.fn<() => void>();

  beforeEach(() => {
    vi.resetAllMocks();
    // Capture callbacks to simulate events from the import worker.
    vi.mocked(onWipeConfirm).mockImplementation(async (cb) => {
      emit = cb;
      return () => { stopFirst(); };
    });
    vi.mocked(onImportComplete).mockImplementation(async (cb) => {
      complete = () => cb({ sources: [], logPath: null });
      return () => { stopComplete(); };
    });
    vi.mocked(pendingWipeConfirm).mockResolvedValue(null);
  });

  it("restores a pending prompt, shows new errors and clears on completion", async () => {
    vi.mocked(pendingWipeConfirm).mockResolvedValue(first);
    const changed = vi.fn();
    const stop = watchWipeConfirm(changed);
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
    let finish!: (prompt: WipeConfirmRequest | null) => void;
    vi.mocked(pendingWipeConfirm).mockImplementation(
      () => new Promise((resolve) => { finish = resolve; }),
    );
    const changed = vi.fn();
    const stop = watchWipeConfirm(changed);
    await settle();
    emit(second);
    finish(first);
    await settle();
    expect(changed.mock.calls).toEqual([[second]]);
    stop();
  });

  it("cleans up and ignores events when unmounted before registration finishes", async () => {
    const changed = vi.fn();
    const stop = watchWipeConfirm(changed);
    stop();
    await settle();
    emit(first);
    expect(changed).not.toHaveBeenCalled();
    expect(pendingWipeConfirm).not.toHaveBeenCalled();
    expect(stopFirst).toHaveBeenCalledTimes(1);
    expect(stopComplete).toHaveBeenCalledTimes(1);
  });
});
