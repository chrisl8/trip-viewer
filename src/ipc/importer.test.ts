import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { startImport } from "./importer";

// Capture the desktop command without starting a real import.
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

describe("startImport", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockResolvedValue(undefined);
  });

  it("passes both choices to the backend", async () => {
    // The backend refuses a call that leaves one out.
    await startImport("/library", [], false, true);
    expect(invoke).toHaveBeenCalledWith("start_import", {
      rootPath: "/library",
      sources: [],
      deleteFromCard: false,
      eventsOnly: true,
    });
  });
});
