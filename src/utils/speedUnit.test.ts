import { expect, it } from "vitest";
import { speedInUnit } from "./speedUnit";

it("shows a speed in either unit", () => {
  expect(speedInUnit(27.78, "kmh")).toEqual({ value: 100, label: "km/h" });
  expect(speedInUnit(27.78, "mph")).toEqual({ value: 62, label: "mph" });
  expect(speedInUnit(0, "kmh").value).toBe(0);
});
