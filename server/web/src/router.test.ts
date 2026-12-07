import { expect, it } from "vitest";
import { jobPath, readRoute, tabUrl } from "./router";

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
    expect(route.view).toBe("console");
    expect(route.jobId).toBeNull();
    expect("cardId" in route).toBe(false);
  }
});
it("keeps job IDs named targets, board, or insights on the console view", () => {
  expect(readRoute(new URL("http://localhost/dashboard/jobs/targets"))).toMatchObject({ view: "console", jobId: "targets" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/board"))).toMatchObject({ view: "console", jobId: "board" });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/insights"))).toMatchObject({ view: "console", jobId: "insights" });
});
it("reads a valid tab and falls back to transcript for an invalid one", () => {
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=result")).tab).toBe("result");
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=bogus")).tab).toBe("transcript");
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1")).tab).toBe("transcript");
});
it("builds a tab URL that keeps filters and drops the default tab", () => {
  const url = new URL("http://localhost/dashboard/jobs/j1?state=running");
  expect(tabUrl(url, "prompt").search).toBe("?state=running&tab=prompt");
  expect(tabUrl(url, "transcript").search).toBe("?state=running");
});
