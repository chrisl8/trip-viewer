import { describe, expect, it, vi } from "vitest";
import { oneFileWindow } from "./oneFileWindow";

describe("oneFileWindow", () => {
  it("ignores a second request while one is open", async () => {
    let choose = (_: string | null) => {};
    const first = oneFileWindow(() => new Promise<string | null>((r) => (choose = r)));
    const second = vi.fn(async () => "/other");
    expect(await oneFileWindow(second)).toBeNull();
    expect(second).not.toHaveBeenCalled();
    choose("/archive");
    expect(await first).toBe("/archive");
  });

  it("opens again after a choice, a cancel or an error", async () => {
    expect(await oneFileWindow(async () => "/a")).toBe("/a");
    expect(await oneFileWindow(async () => null)).toBeNull();
    await expect(
      oneFileWindow(async () => {
        throw new Error("no file window");
      }),
    ).rejects.toThrow("no file window");
    expect(await oneFileWindow(async () => "/b")).toBe("/b");
  });
});
