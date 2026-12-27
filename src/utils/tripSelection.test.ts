import { describe, expect, it } from "vitest";
import { keepVisible, selectionRange } from "./tripSelection";

const order = ["a", "b", "c", "d", "e"];

describe("selectionRange", () => {
  it("selects both ends and everything between, in either direction", () => {
    expect(selectionRange(order, ["b"], "d")).toEqual(["b", "c", "d"]);
    expect(selectionRange(order, ["d"], "b")).toEqual(["b", "c", "d"]);
  });

  it("falls back to the open trip when nothing was clicked yet", () => {
    expect(selectionRange(order, [null, "e"], "c")).toEqual(["c", "d", "e"]);
  });

  it("skips an anchor that a filter has hidden", () => {
    expect(selectionRange(order, ["gone", "a"], "b")).toEqual(["a", "b"]);
  });

  it("selects only the clicked trip without a usable anchor", () => {
    expect(selectionRange(order, [null, null], "c")).toEqual(["c"]);
  });
});

describe("keepVisible", () => {
  it("drops hidden trips", () => {
    expect([...keepVisible(new Set(["a", "x", "c"]), order)]).toEqual([
      "a",
      "c",
    ]);
  });

  it("returns the same set when nothing is hidden", () => {
    const selected = new Set(["a", "c"]);
    expect(keepVisible(selected, order)).toBe(selected);
  });
});
