import { afterEach, expect, it, vi } from "vitest";
import { applyBookmarkRule, type DashboardRoute, jobPath, readRoute, tabUrl } from "./router";

afterEach(() => {
  vi.restoreAllMocks();
  history.replaceState({}, "", "/");
});

it("reads /dashboard/ as live", () => {
  const route: DashboardRoute = readRoute(new URL("http://localhost/dashboard/"));
  expect(route).toEqual({ view: "live", jobId: null, cardId: null, filters: {}, tab: "transcript" });
  expect(readRoute(new URL("http://localhost/dashboard")).view).toBe("live");
});

it("reads /dashboard/?job=<id> as live with that job in the detail pane", () => {
  const route = readRoute(new URL("http://localhost/dashboard/?job=job%2F1&tab=result"));
  expect(route).toEqual({ view: "live", jobId: "job/1", cardId: null, filters: {}, tab: "result" });
});

it("reads /dashboard/jobs?job=<id> with a job parameter and no path ID as jobs with that job open", () => {
  const route = readRoute(new URL("http://localhost/dashboard/jobs?job=job%2F1&state=running&tab=prompt"));
  expect(route).toEqual({
    view: "jobs",
    jobId: "job/1",
    cardId: null,
    filters: { state: "running" },
    tab: "prompt",
  });
  // A path job ID takes precedence over a ?job= query parameter.
  expect(readRoute(new URL("http://localhost/dashboard/jobs/path-job?job=query-job")).jobId).toBe("path-job");
});

it("reads /dashboard/jobs as the jobs list", () => {
  expect(readRoute(new URL("http://localhost/dashboard/jobs"))).toEqual({
    view: "jobs",
    jobId: null,
    cardId: null,
    filters: {},
    tab: "transcript",
  });
  expect(readRoute(new URL("http://localhost/dashboard/jobs/")).view).toBe("jobs");
});

it("reads /dashboard/jobs/<id>?tab=<tab> and encodes jobPath", () => {
  const route = readRoute(new URL("http://localhost/dashboard/jobs/job%2F1?state=running&q=abc&target=pi&tab=prompt"));
  expect(route).toEqual({
    view: "jobs",
    jobId: "job/1",
    cardId: null,
    filters: { state: "running", target: "pi", q: "abc" },
    tab: "prompt",
  });
  expect(jobPath("job/1")).toBe("/dashboard/jobs/job%2F1");
});

it("reads /dashboard/jobs with all five filter parameters", () => {
  const route = readRoute(new URL("http://localhost/dashboard/jobs?state=running&project=p1&agent=adviser&target=pi&q=abc"));
  expect(route).toEqual({
    view: "jobs",
    jobId: null,
    cardId: null,
    filters: { state: "running", project: "p1", agent: "adviser", target: "pi", q: "abc" },
    tab: "transcript",
  });
});

it("reads /dashboard/board with project and card parameters", () => {
  expect(readRoute(new URL("http://localhost/dashboard/board"))).toEqual({
    view: "board",
    jobId: null,
    cardId: null,
    filters: {},
    tab: "transcript",
  });
  expect(readRoute(new URL("http://localhost/dashboard/board/")).view).toBe("board");
  expect(readRoute(new URL("http://localhost/dashboard/board?project=p1&card=card-1"))).toEqual({
    view: "board",
    jobId: null,
    cardId: "card-1",
    filters: { project: "p1" },
    tab: "transcript",
  });
  expect(readRoute(new URL("http://localhost/dashboard/")).cardId).toBeNull();
  expect(readRoute(new URL("http://localhost/dashboard/targets")).cardId).toBeNull();
});

it("reads unknown /dashboard/ paths as live", () => {
  expect(readRoute(new URL("http://localhost/dashboard/targets"))).toEqual({
    view: "live",
    jobId: null,
    cardId: null,
    filters: {},
    tab: "transcript",
  });
  expect(readRoute(new URL("http://localhost/dashboard/insights")).view).toBe("live");
  expect(readRoute(new URL("http://localhost/dashboard/unknown/subpath")).view).toBe("live");
});

it("applies the bookmark rule with history.replaceState for any filter parameter on /dashboard/", () => {
  for (const param of ["state=running", "project=p1", "agent=adviser", "target=pi", "q=needle"]) {
    history.replaceState({}, "", `/dashboard/?${param}`);
    const replaceSpy = vi.spyOn(history, "replaceState");

    const next = applyBookmarkRule();

    expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", `/dashboard/jobs?${param}`);
    expect(location.pathname).toBe("/dashboard/jobs");
    expect(location.search).toBe(`?${param}`);
    expect(next.pathname).toBe("/dashboard/jobs");
    expect(next.search).toBe(`?${param}`);
    replaceSpy.mockRestore();
  }
});

it("preserves multiple parameters and hash when applying the bookmark rule and skips non-bookmark URLs", () => {
  const replaceState = vi.fn();
  const redirected = applyBookmarkRule(new URL("http://localhost/dashboard/?job=j1&state=running&tab=result#top"), { replaceState });
  expect(replaceState).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/jobs?job=j1&state=running&tab=result#top");
  expect(redirected.pathname).toBe("/dashboard/jobs");
  expect(redirected.search).toBe("?job=j1&state=running&tab=result");
  expect(redirected.hash).toBe("#top");
  expect(readRoute(redirected)).toEqual({
    view: "jobs",
    jobId: "j1",
    cardId: null,
    filters: { state: "running" },
    tab: "result",
  });

  replaceState.mockClear();
  for (const untouched of [
    "http://localhost/dashboard/",
    "http://localhost/dashboard/?job=j1",
    "http://localhost/dashboard/jobs?state=running",
    "http://localhost/dashboard/board?project=p1",
  ]) {
    const url = new URL(untouched);
    expect(applyBookmarkRule(url, { replaceState }).href).toBe(url.href);
  }
  expect(replaceState).not.toHaveBeenCalled();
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
