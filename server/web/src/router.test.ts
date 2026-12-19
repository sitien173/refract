import { expect, it } from "vitest";
import { boardPath, daysUrl, jobPath, readRoute, routeRedirect, TABS, tabUrl } from "./router";

it("routes /dashboard and /dashboard/ without console filter parameters to the overview view with no redirect", () => {
  for (const path of ["/dashboard", "/dashboard/", "/dashboard/?utm=1"]) {
    const url = new URL(`http://localhost${path}`);
    expect(readRoute(url)).toEqual({
      view: "overview",
      jobId: null,
      filters: {},
      tab: "transcript",
      days: 7,
    });
    expect(routeRedirect(url)).toBeNull();
  }
});

it("reads ?days=<1|7|30|365> on the overview route and keeps the overview view", () => {
  for (const days of [1, 7, 30, 365] as const) {
    for (const path of [`/dashboard/?days=${days}`, `/dashboard?days=${days}`]) {
      const url = new URL(`http://localhost${path}`);
      expect(readRoute(url)).toEqual({ view: "overview", jobId: null, filters: {}, tab: "transcript", days });
      expect(routeRedirect(url)).toBeNull();
    }
  }
});

it("falls back to 7 days on the overview route for unknown days values", () => {
  for (const bad of ["", "0", "2", "14", "abc", "30.5", "+30", " 30 ", "-1"]) {
    const url = new URL(`http://localhost/dashboard/?days=${encodeURIComponent(bad)}`);
    expect(readRoute(url)).toMatchObject({ view: "overview", days: 7 });
    expect(routeRedirect(url)).toBeNull();
  }
});

it("does not open the console for days alone but still redirects when a console key accompanies days", () => {
  const alone = new URL("http://localhost/dashboard/?days=30");
  expect(routeRedirect(alone)).toBeNull();
  expect(readRoute(alone).view).toBe("overview");
  const withFilter = new URL("http://localhost/dashboard/?days=30&state=failed");
  expect(routeRedirect(withFilter)).toBe("/dashboard/jobs?days=30&state=failed");
  expect(readRoute(withFilter)).toMatchObject({ view: "console", filters: { state: "failed" }, days: 7 });
});

it("redirects /dashboard/ with any console filter or cursor parameter to /dashboard/jobs keeping all parameters", () => {
  for (const query of ["state=failed", "project=p1", "repo=%2Fwork%2Frefract", "agent=adviser", "target=codex-main", "q=needle", "cursor=abc123", "state=failed&q=err&extra=1"]) {
    const url = new URL(`http://localhost/dashboard/?${query}`);
    expect(routeRedirect(url)).toBe(`/dashboard/jobs?${query}`);
    expect(readRoute(url).view).toBe("console");
  }
  expect(readRoute(new URL("http://localhost/dashboard/?repo=%2Fwork%2Frefract&q=err"))).toEqual({
    view: "console",
    jobId: null,
    filters: { repo: "/work/refract", q: "err" },
    tab: "transcript",
    days: 7,
  });
  expect(readRoute(new URL("http://localhost/dashboard/?state=failed&q=err"))).toEqual({
    view: "console",
    jobId: null,
    filters: { state: "failed", q: "err" },
    tab: "transcript",
    days: 7,
  });
  expect(routeRedirect(new URL("http://localhost/dashboard?state=failed#top"))).toBe("/dashboard/jobs?state=failed#top");
});

it("routes /dashboard/jobs and deep links to the console view without redirecting", () => {
  for (const path of ["/dashboard/jobs", "/dashboard/jobs/"]) {
    const url = new URL(`http://localhost${path}?state=running`);
    expect(readRoute(url)).toEqual({
      view: "console",
      jobId: null,
      filters: { state: "running" },
      tab: "transcript",
      days: 7,
    });
    expect(routeRedirect(url)).toBeNull();
  }
  const jobUrl = new URL("http://localhost/dashboard/jobs/job%2F1?state=running&q=abc&target=pi");
  const route = readRoute(jobUrl);
  expect(route).toEqual({ view: "console", jobId: "job/1", filters: { state: "running", target: "pi", q: "abc" }, tab: "transcript", days: 7 });
  expect(routeRedirect(jobUrl)).toBeNull();
  expect("cardId" in route).toBe(false);
  expect(jobPath("job/1")).toBe("/dashboard/jobs/job%2F1");
});

it("sends the removed /dashboard/insights, /dashboard/targets, and /dashboard/usage paths to the overview view with a redirect to /dashboard/", () => {
  for (const base of ["/dashboard/insights", "/dashboard/targets", "/dashboard/usage"]) {
    for (const path of [base, `${base}/`, `${base}?days=30`, `${base}/?days=365&state=failed`]) {
      const url = new URL(`http://localhost${path}`);
      expect(readRoute(url)).toEqual({ view: "overview", jobId: null, filters: {}, tab: "transcript", days: 7 });
      expect(routeRedirect(url)).toBe("/dashboard/");
    }
  }
});

it("builds an overview URL with the selected days value", () => {
  const base = new URL("http://localhost/dashboard/");
  expect(daysUrl(base, 30).search).toBe("?days=30");
  expect(daysUrl(new URL("http://localhost/dashboard/?days=30"), 7).search).toBe("?days=7");
  expect(daysUrl(base, 1).search).toBe("?days=1");
  expect(daysUrl(base, 365).search).toBe("?days=365");
});

it("replaces unknown /dashboard/... paths with /dashboard/ and resolves them to overview", () => {
  for (const path of ["/dashboard/board", "/dashboard/board/", "/dashboard/board?card=card-1", "/dashboard/unknown", "/dashboard/jobs/a/b"]) {
    const url = new URL(`http://localhost${path}`);
    const route = readRoute(url);
    expect(route).toEqual({ view: "overview", jobId: null, filters: {}, tab: "transcript", days: 7 });
    expect(routeRedirect(url)).toBe("/dashboard/");
    expect("cardId" in route).toBe(false);
  }
});

it("keeps job IDs named targets, board, insights, overview, or usage on the console view", () => {
  for (const id of ["targets", "board", "insights", "overview", "usage"]) {
    const url = new URL(`http://localhost/dashboard/jobs/${id}`);
    expect(readRoute(url)).toMatchObject({ view: "console", jobId: id });
    expect(routeRedirect(url)).toBeNull();
  }
});

it("reads a valid tab and falls back to transcript for an invalid one", () => {
  expect(TABS).toEqual(["transcript", "prompt", "result", "metadata", "attempts"]);
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=result")).tab).toBe("result");
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=attempts")).tab).toBe("attempts");
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1?tab=bogus")).tab).toBe("transcript");
  expect(readRoute(new URL("http://localhost/dashboard/jobs/j1")).tab).toBe("transcript");
});

it("builds a tab URL that keeps filters and drops the default tab", () => {
  const url = new URL("http://localhost/dashboard/jobs/j1?state=running");
  expect(tabUrl(url, "prompt").search).toBe("?state=running&tab=prompt");
  expect(tabUrl(url, "attempts").search).toBe("?state=running&tab=attempts");
  expect(tabUrl(url, "transcript").search).toBe("?state=running");
});

it("reads show_dismissed and show_removed filters when set to 1 and redirects overview URLs carrying them", () => {
  for (const query of ["show_dismissed=1", "show_removed=1", "show_dismissed=1&show_removed=1"]) {
    const overviewUrl = new URL(`http://localhost/dashboard/?${query}`);
    expect(routeRedirect(overviewUrl)).toBe(`/dashboard/jobs?${query}`);
    expect(readRoute(overviewUrl).view).toBe("console");
  }

  expect(readRoute(new URL("http://localhost/dashboard/jobs?show_dismissed=1&show_removed=1")).filters).toEqual({
    show_dismissed: "1",
    show_removed: "1",
  });
  expect(readRoute(new URL("http://localhost/dashboard/jobs?show_dismissed=0&show_removed=false")).filters).toEqual({});
});

it("routes the board list and a board page to the boards view without a redirect", () => {
  for (const path of ["/dashboard/boards", "/dashboard/boards/"]) {
    const url = new URL(`http://localhost${path}`);
    expect(readRoute(url)).toEqual({ view: "boards", jobId: null, boardId: null, filters: {}, tab: "transcript", days: 7 });
    expect(routeRedirect(url)).toBeNull();
  }
  const board = new URL(`http://localhost${boardPath("a/b c")}`);
  expect(board.pathname).toBe("/dashboard/boards/a%2Fb%20c");
  expect(readRoute(board)).toMatchObject({ view: "boards", boardId: "a/b c" });
  expect(routeRedirect(board)).toBeNull();
});
