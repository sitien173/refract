import { expect, it } from "vitest";
import { jobPath, readRoute, tabUrl, usagePath } from "./router";

it("restores deep-linked job and filters under the Vite dashboard base", () => {
  const route = readRoute(new URL("http://localhost/dashboard/jobs/job%2F1?state=running&q=abc&target=pi"));
  expect(route).toEqual({ view: "console", jobId: "job/1", filters: { state: "running", target: "pi", q: "abc" }, tab: "transcript" });
  expect("cardId" in route).toBe(false);
  expect(jobPath("job/1")).toBe("/dashboard/jobs/job%2F1");
});

it("resolves legacy board, targets, and insights paths to the console view without cardId", () => {
  for (const path of [
    "/dashboard/board",
    "/dashboard/board/",
    "/dashboard/board?card=card-1",
    "/dashboard/targets",
    "/dashboard/targets/",
    "/dashboard/insights",
    "/dashboard/insights/",
  ]) {
    const route = readRoute(new URL(`http://localhost${path}`));
    expect(route).toEqual({ view: "console", jobId: null, filters: {}, tab: "transcript" });
    expect("cardId" in route).toBe(false);
  }
});

it("keeps job IDs named targets, board, insights, or usage on the console view", () => {
  expect(readRoute(new URL("http://localhost/dashboard/jobs/targets"))).toMatchObject({ view: "console", jobId: "targets" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/board"))).toMatchObject({ view: "console", jobId: "board" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/insights"))).toMatchObject({ view: "console", jobId: "insights" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/usage"))).toMatchObject({ view: "console", jobId: "usage" });
});

it("reads a valid tab and falls back to transcript for an invalid one", () => {
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=result"))).toMatchObject({ view: "console", tab: "result" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=bogus"))).toMatchObject({ view: "console", tab: "transcript" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1"))).toMatchObject({ view: "console", tab: "transcript" });
});

it("builds a tab URL that keeps filters and drops the default tab", () => {
  const url = new URL("http://localhost/dashboard/jobs/j1?state=running");
  expect(tabUrl(url, "prompt").search).toBe("?state=running&tab=prompt");
  expect(tabUrl(url, "transcript").search).toBe("?state=running");
});

it("parses the usage view with default 7 days and valid day windows", () => {
  expect(readRoute(new URL("http://localhost/dashboard/usage"))).toEqual({ view: "usage", days: 7 });
  expect(readRoute(new URL("http://localhost/dashboard/usage/"))).toEqual({ view: "usage", days: 7 });
  expect(readRoute(new URL("http://localhost/dashboard/usage?days=1"))).toEqual({ view: "usage", days: 1 });
  expect(readRoute(new URL("http://localhost/dashboard/usage?days=7"))).toEqual({ view: "usage", days: 7 });
  expect(readRoute(new URL("http://localhost/dashboard/usage?days=30"))).toEqual({ view: "usage", days: 30 });
  expect(readRoute(new URL("http://localhost/dashboard/usage?days=365"))).toEqual({ view: "usage", days: 365 });
});

it("falls back to 7 days for invalid usage days query parameters", () => {
  for (const raw of ["", "0", "-7", "14", "999", "abc", "7.5", "07"]) {
    expect(readRoute(new URL(`http://localhost/dashboard/usage?days=${encodeURIComponent(raw)}`))).toEqual({ view: "usage", days: 7 });
  }
});

it("builds usage paths and omits the default 7-day query parameter", () => {
  expect(usagePath()).toBe("/dashboard/usage");
  expect(usagePath(7)).toBe("/dashboard/usage");
  expect(usagePath(1)).toBe("/dashboard/usage?days=1");
  expect(usagePath(30)).toBe("/dashboard/usage?days=30");
  expect(usagePath(365)).toBe("/dashboard/usage?days=365");
});
