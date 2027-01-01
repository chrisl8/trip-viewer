import { expect, it, vi } from "vitest";

const registered: string[] = [];
let allow: () => void;
const allowed = new Promise<void>((resolve) => (allow = resolve));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string) => {
    await allowed;
    registered.push(name);
    return () => {};
  },
}));

it("is ready only when every listener is, and adds them once", async () => {
  const { listenForImport } = await import("./importEvents");
  let ready = false;
  const first = listenForImport().then(() => (ready = true));
  await Promise.resolve();
  expect(ready).toBe(false);

  allow();
  await first;
  await listenForImport();
  expect(registered.sort()).toEqual([
    "import:complete",
    "import:phase",
    "import:progress",
    "import:unknowns",
    "import:warning",
  ]);
});
