import { expect, it } from "vitest";
import { brief, clip } from "./brief";

it("clips to the first line and 80 characters", () => {
  expect(clip("a\nb")).toBe("a");
  expect(clip("x".repeat(100))).toBe(`${"x".repeat(80)}…`);
});

it("picks the first known key of an object input", () => {
  expect(brief({ path: "/p", command: "ls" })).toBe("ls");
  expect(brief({ other: "x" })).toBe("");
  expect(brief(undefined)).toBe("");
});
