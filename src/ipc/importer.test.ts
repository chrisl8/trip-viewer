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

  it("imports all footage unless events-only mode is requested", async () => {
    // Existing callers must retain the default behavior.
    await startImport("/library", []);
    expect(invoke).toHaveBeenCalledWith("start_import", {
      rootPath: "/library",
      sources: [],
      eventsOnly: false,
    });
  });

  it("passes the events-only choice to the backend", async () => {
    // The backend reads this camel-case argument to filter files before copying.
    await startImport("/library", [], true);
    expect(invoke).toHaveBeenCalledWith("start_import", {
      rootPath: "/library",
      sources: [],
      eventsOnly: true,
    });
  });
});
