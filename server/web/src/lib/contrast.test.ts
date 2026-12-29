import { expect, it } from "vitest";
import { contrastRatio } from "./contrast";

it("returns the WCAG contrast ratio for known pairs in either order", () => {
  expect(contrastRatio("#000000", "#ffffff")).toBeCloseTo(21, 5);
  expect(contrastRatio("#ffffff", "#000000")).toBeCloseTo(21, 5);
  expect(contrastRatio("#777777", "#ffffff")).toBeCloseTo(4.48, 2);
  expect(contrastRatio("#0000ff", "#ffffff")).toBeCloseTo(8.59, 2);
  expect(contrastRatio("#123456", "#123456")).toBe(1);
});

it("rejects a color that is not a 6-digit hex value", () => {
  expect(() => contrastRatio("red", "#ffffff")).toThrow("red");
});
