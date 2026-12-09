import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { DashboardApiError, type JobPage, type Overview, type Quotas, type StatsDays, type StatsResponse, type TargetsResponse } from "./api";
import { deferred, settle } from "./test/async";
import { mockMotion } from "./test/motion";
import { createQueryWrapper, createTestQueryClient } from "./test/query";

const api = vi.hoisted(() => ({
  getJobs: vi.fn(),
  getJob: vi.fn(),
  getJobOutput: vi.fn(),
  getOverview: vi.fn(),
  getQuotas: vi.fn(),
  getStats: vi.fn(),
  getTargets: vi.fn(),
  getUpdate: vi.fn(),
  postJobAction: vi.fn(),
  submitFromJob: vi.fn(),
}));
vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...api }));

const transcriptRenders = vi.hoisted(() => [] as { path: string; texts: string[] }[]);
vi.mock("./components/TranscriptView", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./components/TranscriptView")>();
  return {
    TranscriptView: (props: Parameters<typeof actual.TranscriptView>[0]) => {
      transcriptRenders.push({ path: location.pathname, texts: (props.rows ?? []).map((row) => row.text) });
      return actual.TranscriptView(props);
    },
  };
});

const detailRenders = vi.hoisted(() => [] as { path: string; status: unknown; loading: boolean; error: unknown }[]);
vi.mock("./components/JobDetail", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./components/JobDetail")>();
  return {
    JobDetail: (props: Parameters<typeof actual.JobDetail>[0]) => {
      detailRenders.push({ path: location.pathname, status: props.outputStatus, loading: Boolean(props.outputLoading), error: props.outputError });
      return actual.JobDetail(props);
    },
  };
});

const options = { states: [], projects: [], agents: [], targets: [] };
const jobsPage = (ids: string[], next_cursor: string | null = null, state = "queued") =>
  ({ jobs: ids.map((id) => ({ id, state, session: id })), next_cursor, options }) as unknown as JobPage;
const sampleTargets = (): TargetsResponse => ({
  targets: [
    {
      id: "codex-main",
      model: "gpt-5",
      backend: "codex",
      max_concurrency: 2,
      active: 1,
      healthy: true,
      circuit_open_until: "",
      breaker_state: "closed",
      cooldown_s: 0,
      probing: false,
    },
  ],
  config: {
    attempted_at: "",
    successful_at: "",
    source_path: "/etc/refract.toml",
    modification_time: "",
    revision: "rev-1",
    valid: true,
    latest_error: "",
    last_known_good_revision: "rev-1",
  },
});
const sampleStats = (days: StatsDays = 7, succeeded = 2): StatsResponse => ({
  days,
  work_delegated: {
    by_agent: { consult: { succeeded } },
    by_state: { succeeded },
    breakdown: [{ profile: "default", agent: "consult", target: "codex-main", state: "succeeded", jobs: succeeded }],
    worker_hours: days === 30 ? 3.5 : 1.25,
    success_rate: 1,
    daily: { "2026-11-10": { succeeded, failed: 0 } },
  },
  failover_saves: { skipped_targets: 1, retries: 0, attempts_by_reason: { initial: succeeded, fallback: 1 }, unknown_skipped_targets: 0, unknown_attempts: 0 },
  tokens: {
    total: { input: 1000, uncached_input: 600, output: 200, cache_read: 400, cache_write: 0, jobs: succeeded, cache_hit_ratio: 0.4 },
    by_backend: { codex: { input: 1000, uncached_input: 600, output: 200, cache_read: 400, cache_write: 0, jobs: succeeded, cache_hit_ratio: 0.4 } },
    by_model: { "gpt-5": { input: 1000, uncached_input: 600, output: 200, cache_read: 400, cache_write: 0, jobs: succeeded, cache_hit_ratio: 0.4 } },
    by_target: { "codex-main": { input: 1000, uncached_input: 600, output: 200, cache_read: 400, cache_write: 0, jobs: succeeded, cache_hit_ratio: 0.4 } },
  },
});
const sampleOverview = (overrides: Partial<Overview> = {}): Overview => ({
  now: "2026-12-08T10:00:00Z",
  counts: { running: 0, queued: 0 },
  active: [],
  recent_failures: { since: "2026-12-07T10:00:00Z", count: 0, jobs: [] },
  ...overrides,
});
const detailOf = (id: string, state = "failed", pending_question: unknown = null) => ({
  id,
  state,
  prompt: "p",
  result: { text: "r" },
  pending_question,
});
const sampleQuotas: Quotas = {
  probing: true,
  providers: [
    {
      id: "claude",
      label: "Claude",
      status: "ok",
      stale: false,
      fetched_at: "2026-12-08T10:00:00+00:00",
      hint: null,
      windows: [{ id: "five_hour", label: "5h", used_percent: 25, window_minutes: 300, resets_at: "2026-12-08T12:00:00+00:00" }],
    },
    { id: "codex", label: "Codex", status: "disabled", stale: false, fetched_at: null, hint: "Quota probes are off", windows: [] },
    { id: "antigravity", label: "Antigravity", status: "unavailable", stale: false, fetched_at: null, hint: "agy usage timed out", windows: [] },
  ],
};
const announcements = () => screen.getByRole("status", { name: "Announcements" });

let queryClient = createTestQueryClient();
const renderApp = () => render(<App />, { wrapper: createQueryWrapper(queryClient) });

beforeEach(() => {
  vi.useFakeTimers();
  queryClient = createTestQueryClient();
  history.replaceState({}, "", "/dashboard/jobs/old?state=running&q=needle");
  api.getJobs.mockResolvedValue(jobsPage([]));
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id)));
  api.getJobOutput.mockResolvedValue({ events: [], next: 0, has_more: false, available: true, state: "failed", terminal: true });
  api.getOverview.mockResolvedValue(sampleOverview());
  api.getQuotas.mockResolvedValue(sampleQuotas);
  api.getStats.mockImplementation((days: StatsDays) => Promise.resolve(sampleStats(days)));
  api.getTargets.mockResolvedValue(sampleTargets());
  api.getUpdate.mockResolvedValue({ update_available: false, latest_version: null });
  api.postJobAction.mockResolvedValue({ job_id: "new-job", state: "queued" });
  api.submitFromJob.mockResolvedValue({ job_id: "new-job", state: "queued", from_job: "old" });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(document, "startViewTransition");
  vi.useRealTimers();
  vi.clearAllMocks();
});

it("loads the next cursor page after a nonempty first page and keeps both", async () => {
  api.getJobs.mockImplementation((filters: Record<string, string>) => Promise.resolve(filters.cursor ? jobsPage(["later"]) : jobsPage(["first"], "cursor-1")));
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(screen.getByRole("button", { name: /first/ })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Load more jobs" }));
  await settle();
  expect(screen.getByRole("button", { name: /first/ })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /later/ })).toBeInTheDocument();
  expect(api.getJobs).toHaveBeenCalledWith({ cursor: "cursor-1" }, expect.any(AbortSignal));
  expect(screen.queryByRole("button", { name: "Load more jobs" })).not.toBeInTheDocument();
});

it("discards a late load-more response after the filter changes", async () => {
  const late = deferred<JobPage>();
  api.getJobs.mockImplementation((filters: Record<string, string>) => {
    if (filters.cursor) return late.promise;
    return Promise.resolve(filters.q === "fresh" ? jobsPage(["fresh-job"]) : jobsPage(["first"], "cursor-1"));
  });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Load more jobs" }));
  fireEvent.change(screen.getByLabelText("Search"), { target: { value: "fresh" } });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await settle();
  expect(screen.getByRole("button", { name: /fresh-job/ })).toBeInTheDocument();
  await act(async () => late.resolve(jobsPage(["stale-job"], "stale-cursor")));
  await settle();
  expect(screen.queryByRole("button", { name: /stale-job/ })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Load more jobs" })).not.toBeInTheDocument();
  expect(location.search).toBe("?q=fresh");
});

it("renders OverviewView on /dashboard/ without running the job list query, polls targets and overview, and debounces stats refreshes", async () => {
  const sources: { onmessage: ((event: { data: string }) => void) | null }[] = [];
  vi.stubGlobal(
    "EventSource",
    class {
      onopen = null;
      onmessage: ((event: { data: string }) => void) | null = null;
      onerror = null;
      readyState = 1;
      constructor() {
        sources.push(this);
      }
      close() {}
    },
  );
  const start = mockMotion();

  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();

  expect(screen.getByRole("heading", { level: 1, name: "Overview" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
  expect(api.getJobs).not.toHaveBeenCalled();
  expect(api.getOverview).toHaveBeenCalledTimes(1);
  expect(api.getTargets).toHaveBeenCalledTimes(1);
  expect(api.getQuotas).toHaveBeenCalledTimes(1);
  expect(api.getStats).toHaveBeenCalledWith(7, expect.any(Number), expect.any(AbortSignal));

  const nav = screen.getByRole("navigation", { name: "Views" });
  const navBar = nav.closest("header") as HTMLElement;
  expect(within(nav).getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  expect(within(nav).getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current");
  expect(within(nav).getByRole("link", { name: "Usage" })).not.toHaveAttribute("aria-current");
  expect(screen.queryByRole("navigation", { name: "Dashboard" })).not.toBeInTheDocument();
  expect(within(navBar).getByRole("region", { name: "Quota summary" })).toBeInTheDocument();

  // Live SSE step frame refreshes overview immediately without touching stats or starting a View Transition.
  const statsCallsBefore = api.getStats.mock.calls.length;
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j1", kind: "steps" }) }));
  await settle();
  expect(api.getOverview).toHaveBeenCalledTimes(2);
  expect(api.getStats).toHaveBeenCalledTimes(statsCallsBefore);
  expect(start).not.toHaveBeenCalled();

  // Terminal SSE frame debounces stats for 10 s.
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j1", kind: "terminal" }) }));
  await settle(9_999);
  expect(api.getStats).toHaveBeenCalledTimes(statsCallsBefore);
  await settle(1);
  expect(api.getStats).toHaveBeenCalledTimes(statsCallsBefore + 1);
  expect(start).not.toHaveBeenCalled();

  // Clicking a tile navigates with a View Transition to the filtered console.
  const summary = screen.getByRole("region", { name: "Status summary" });
  fireEvent.click(within(summary).getAllByRole("link")[2]);
  await settle();
  expect(start).toHaveBeenCalledTimes(1);
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("?state=running");
  expect(api.getJobs).toHaveBeenCalled();
});

it("redirects /dashboard/?state=failed to /dashboard/jobs?state=failed via replaceState keeping all parameters", async () => {
  api.getJobs.mockResolvedValue(jobsPage(["failed-job"], null, "failed"));
  history.replaceState({}, "", "/dashboard/?state=failed&q=boom&cursor=c1");
  const pushSpy = vi.spyOn(history, "pushState");
  const replaceSpy = vi.spyOn(history, "replaceState");

  renderApp();
  await settle();

  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("?state=failed&q=boom&cursor=c1");
  expect(pushSpy).not.toHaveBeenCalled();
  expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/jobs?state=failed&q=boom&cursor=c1");
  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  expect(api.getOverview).not.toHaveBeenCalled();
  expect(api.getJobs).toHaveBeenCalledWith({ state: "failed", q: "boom" }, expect.any(AbortSignal));
});

it("renders the console heading, region, view navigation, and success token dot on console routes", async () => {
  api.getJobs.mockResolvedValue(jobsPage(["done-job"], null, "succeeded"));
  for (const path of ["/dashboard/jobs", "/dashboard/jobs/"]) {
    cleanup();
    queryClient = createTestQueryClient();
    api.getTargets.mockClear();
    api.getOverview.mockClear();
    history.replaceState({}, "", path);
    renderApp();
    await settle();
    expect(screen.getByRole("heading", { level: 1, name: "Refract dashboard" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
    const nav = screen.getByRole("navigation", { name: "Views" });
    expect(within(nav).getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
    expect(within(nav).getByRole("link", { name: "Overview" })).not.toHaveAttribute("aria-current");
    expect(within(nav).getByRole("link", { name: "Insights" })).not.toHaveAttribute("aria-current");
    expect(within(nav).getByRole("link", { name: "Targets" })).not.toHaveAttribute("aria-current");
    expect(within(nav).getByRole("link", { name: "Usage" })).not.toHaveAttribute("aria-current");
    expect(screen.queryByRole("navigation", { name: "Dashboard" })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
    expect(screen.getByRole("status", { name: "Live updates" })).toHaveTextContent("Reconnecting");
    expect(api.getOverview).not.toHaveBeenCalled();
    expect(api.getTargets).not.toHaveBeenCalled();
    expect(api.getStats).not.toHaveBeenCalled();

    const jobButton = screen.getByRole("button", { name: /done-job/ });
    expect(jobButton.querySelector(".bg-success")).not.toBeNull();
    expect(jobButton.innerHTML).not.toContain("#34c759");
  }
});

it("navigates to Usage from Views navigation, keeps the quota strip, skips other view queries, and links to Insights", async () => {
  mockMotion({ transitions: false });
  const fetchSpy = vi.spyOn(globalThis, "fetch");
  history.replaceState({}, "", "/dashboard/usage");
  renderApp();
  await settle();

  expect(screen.getByRole("heading", { level: 1, name: "Usage" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Provider quotas" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
  expect(screen.queryByRole("navigation", { name: "Dashboard" })).not.toBeInTheDocument();

  const nav = screen.getByRole("navigation", { name: "Views" });
  expect(within(nav).getByRole("link", { name: "Usage" })).toHaveAttribute("aria-current", "page");
  expect(api.getQuotas).toHaveBeenCalledTimes(1);
  expect(api.getJobs).not.toHaveBeenCalled();
  expect(api.getJob).not.toHaveBeenCalled();
  expect(api.getJobOutput).not.toHaveBeenCalled();
  expect(api.getOverview).not.toHaveBeenCalled();
  expect(api.getTargets).not.toHaveBeenCalled();
  expect(api.getStats).not.toHaveBeenCalled();

  const main = screen.getByRole("main");
  fireEvent.click(within(main).getByRole("link", { name: "Insights" }));
  await settle();

  expect(location.pathname).toBe("/dashboard/insights");
  expect(screen.getByRole("heading", { level: 1, name: "Insights" })).toBeInTheDocument();
  expect(within(nav).getByRole("link", { name: "Insights" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
  expect(api.getStats).toHaveBeenCalledWith(7, expect.any(Number), expect.any(AbortSignal));

  history.replaceState({}, "", "/dashboard/usage");
  act(() => window.dispatchEvent(new PopStateEvent("popstate")));
  await settle();
  expect(screen.getByRole("heading", { level: 1, name: "Usage" })).toBeInTheDocument();
  expect(fetchSpy).not.toHaveBeenCalled();
});

it("shares one quota query across views with one poll per 120 s", async () => {
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  const nav = screen.getByRole("navigation", { name: "Views" });
  await settle(20_000);
  fireEvent.click(within(nav).getByRole("link", { name: "Usage" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/usage");
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(99_999);
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(1);
  expect(api.getQuotas).toHaveBeenCalledTimes(2);

  fireEvent.click(within(nav).getByRole("link", { name: "Jobs" }));
  await settle(20_000);
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(api.getQuotas).toHaveBeenCalledTimes(2);
});

it("refreshes quotas on Usage view with refresh=1, disables while pending, updates header strip cache, and shows failures", async () => {
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/usage");
  renderApp();
  await settle();

  const strip = screen.getByRole("region", { name: "Quota summary" });
  expect(within(strip).getByText("5h 25% used")).toBeInTheDocument();

  const updatedQuotas: Quotas = {
    probing: true,
    providers: [
      {
        id: "claude",
        label: "Claude",
        status: "ok",
        stale: false,
        fetched_at: "2026-12-08T10:05:00+00:00",
        hint: null,
        windows: [{ id: "five_hour", label: "5h", used_percent: 60, window_minutes: 300, resets_at: "2026-12-08T12:00:00+00:00" }],
      },
      sampleQuotas.providers[1],
      sampleQuotas.providers[2],
    ],
  };

  let resolveRefresh!: (value: Quotas) => void;
  api.getQuotas.mockImplementationOnce(
    () =>
      new Promise<Quotas>((resolve) => {
        resolveRefresh = resolve;
      }),
  );

  const refreshButton = screen.getByRole("button", { name: "Refresh quotas" });
  expect(refreshButton).toBeEnabled();
  fireEvent.click(refreshButton);
  await settle();

  expect(api.getQuotas).toHaveBeenLastCalledWith({ refresh: true });
  expect(refreshButton).toHaveAttribute("aria-disabled", "true");

  await act(async () => {
    resolveRefresh(updatedQuotas);
    await vi.advanceTimersByTimeAsync(0);
  });

  expect(refreshButton).toBeEnabled();
  expect(within(strip).getByText("5h 60% used")).toBeInTheDocument();
  const claudeCard = screen.getByRole("article", { name: "Claude quota" });
  expect(within(claudeCard).getByText("60% used")).toBeInTheDocument();

  api.getQuotas.mockRejectedValueOnce(new DashboardApiError("Quota probe offline", 503, "http_error"));
  fireEvent.click(refreshButton);
  await settle();

  expect(refreshButton).toBeEnabled();
  const quotasRegion = screen.getByRole("region", { name: "Provider quotas" });
  expect(within(quotasRegion).getByRole("status")).toHaveTextContent("Showing last loaded quotas. Refreshing failed: Quota probe offline");
  expect(within(strip).getByText("5h 60% used")).toBeInTheDocument();
});

it("replaces unknown /dashboard/... paths with /dashboard/ via replaceState and renders Overview", async () => {
  for (const path of ["/dashboard/board", "/dashboard/board?card=card-1", "/dashboard/unknown"]) {
    cleanup();
    queryClient = createTestQueryClient();
    api.getJobs.mockClear();
    api.getOverview.mockClear();
    history.replaceState({}, "", path);
    const replaceSpy = vi.spyOn(history, "replaceState");
    renderApp();
    await settle();
    expect(location.pathname).toBe("/dashboard/");
    expect(location.search).toBe("");
    expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/");
    expect(screen.getByRole("heading", { level: 1, name: "Overview" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
    expect(api.getJobs).not.toHaveBeenCalled();
    expect(api.getOverview).toHaveBeenCalled();
    replaceSpy.mockRestore();
  }
});

it("renders InsightsView on /dashboard/insights with URL days switching, stale data retention, and debounced SSE refreshes", async () => {
  const sources: { onmessage: ((event: { data: string }) => void) | null }[] = [];
  vi.stubGlobal(
    "EventSource",
    class {
      onopen = null;
      onmessage: ((event: { data: string }) => void) | null = null;
      onerror = null;
      readyState = 1;
      constructor() {
        sources.push(this);
      }
      close() {}
    },
  );

  const slow30 = deferred<StatsResponse>();
  api.getStats.mockImplementation((days: StatsDays) => {
    if (days === 30) return slow30.promise;
    return Promise.resolve(sampleStats(days, days === 7 ? 2 : 5));
  });

  history.replaceState({}, "", "/dashboard/insights?days=bogus");
  renderApp();
  await settle();

  expect(screen.getByRole("heading", { level: 1, name: "Insights" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
  expect(api.getJobs).not.toHaveBeenCalled();
  expect(api.getTargets).not.toHaveBeenCalled();
  expect(api.getStats).toHaveBeenCalledWith(7, expect.any(Number), expect.any(AbortSignal));
  expect(screen.getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "true");

  const nav = screen.getByRole("navigation", { name: "Views" });
  expect(within(nav).getByRole("link", { name: "Insights" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByText("Worker hours", { selector: "dt" }).nextElementSibling).toHaveTextContent("1.25");

  // Switching to 30 days updates URL immediately and keeps 7-day data visible while refetching
  fireEvent.click(screen.getByRole("button", { name: "30 days" }));
  await settle();
  expect(location.search).toBe("?days=30");
  expect(screen.getByRole("button", { name: "30 days" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("Worker hours", { selector: "dt" }).nextElementSibling).toHaveTextContent("1.25");

  await act(async () => slow30.resolve(sampleStats(30, 9)));
  await settle();
  expect(screen.getByText("Worker hours", { selector: "dt" }).nextElementSibling).toHaveTextContent("3.50");

  // SSE steps frame causes no stats refetch; burst of terminal frames causes one refetch after 10 s
  const callsBefore = api.getStats.mock.calls.length;
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j1", kind: "steps" }) }));
  await settle(20_000);
  expect(api.getStats).toHaveBeenCalledTimes(callsBefore);

  api.getStats.mockResolvedValue(sampleStats(30, 11));
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j1", kind: "terminal" }) }));
  await settle(4_000);
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j2", kind: "terminal" }) }));
  await settle(9_999);
  expect(api.getStats).toHaveBeenCalledTimes(callsBefore);
  await settle(1);
  expect(api.getStats).toHaveBeenCalledTimes(callsBefore + 1);
  expect(screen.getByText("Jobs finished", { selector: "dt" }).nextElementSibling).toHaveTextContent("11");
});

it("renders TargetsView on /dashboard/targets without running the job list query, polls targets every 15 s, and keeps data on refresh failure", async () => {
  api.getTargets.mockResolvedValueOnce(sampleTargets()).mockRejectedValue(new DashboardApiError("Targets unavailable", 500, "http_error"));
  history.replaceState({}, "", "/dashboard/targets");
  renderApp();
  await settle();

  expect(screen.getByRole("heading", { level: 1, name: "Targets" })).toBeInTheDocument();
  expect(screen.getByText("codex-main")).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
  expect(api.getJobs).not.toHaveBeenCalled();
  expect(api.getTargets).toHaveBeenCalledTimes(1);

  const nav = screen.getByRole("navigation", { name: "Views" });
  expect(within(nav).getByRole("link", { name: "Targets" })).toHaveAttribute("aria-current", "page");
  expect(within(nav).getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current");

  // 15 s poll fails: keeps last good data and shows Refresh failed
  await settle(15_000);
  expect(api.getTargets).toHaveBeenCalledTimes(2);
  expect(screen.getByRole("alert")).toHaveTextContent("Refresh failed: Targets unavailable");
  expect(screen.getByText("codex-main")).toBeInTheDocument();

  // Navigating back to Jobs stops targets polling and starts job list loading
  fireEvent.click(within(nav).getByRole("link", { name: "Jobs" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  expect(api.getJobs).toHaveBeenCalled();
  const targetsCallsBefore = api.getTargets.mock.calls.length;
  await settle(30_000);
  expect(api.getTargets).toHaveBeenCalledTimes(targetsCallsBefore);
});

it("shows Live when the SSE stream opens and Reconnecting after an error", async () => {
  const sources: { onopen: (() => void) | null; onerror: (() => void) | null; readyState: number }[] = [];
  vi.stubGlobal(
    "EventSource",
    class {
      onopen: (() => void) | null = null;
      onmessage = null;
      onerror: (() => void) | null = null;
      readyState = 0;
      constructor() {
        sources.push(this);
      }
      close() {
        this.readyState = 2;
      }
    },
  );
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  const status = screen.getByRole("status", { name: "Live updates" });
  expect(status).toHaveTextContent("Reconnecting");

  await act(async () => {
    sources[0].readyState = 1;
    sources[0].onopen?.();
  });
  expect(status).toHaveTextContent("Live");

  await act(async () => {
    sources[0].readyState = 2;
    sources[0].onerror?.();
  });
  expect(status).toHaveTextContent("Reconnecting");
});

it("keeps a failed answer draft and refetches a stale pending question", async () => {
  const pending = { question_id: "q1", text: "Proceed?" };
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running", pending)));
  api.postJobAction.mockRejectedValue(new DashboardApiError("Question expired", 409, "invalid_state"));
  history.replaceState({}, "", "/dashboard/jobs/old");
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Answer question" }));
  fireEvent.change(screen.getByLabelText("Your answer"), { target: { value: "Keep this" } });
  const callsBefore = api.getJob.mock.calls.length;
  fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
  await settle();
  expect(screen.getByRole("alert")).toHaveTextContent("Question expired");
  expect(screen.getByLabelText("Your answer")).toHaveValue("Keep this");
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  expect(api.getJob.mock.calls.length).toBeGreaterThan(callsBefore);
});

it("restores deep-link filters, selects the retry job, and keeps the retry announcement", async () => {
  renderApp();
  await settle();
  expect(screen.getByRole("heading", { name: "Job old" })).toBeInTheDocument();
  expect(screen.getByLabelText("Search")).toHaveValue("needle");
  fireEvent.click(screen.getByRole("button", { name: "Retry job" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs/new-job");
  expect(location.search).toBe("?state=running&q=needle");
  expect(api.submitFromJob).toHaveBeenCalledWith("old");
  expect(screen.getByRole("heading", { name: "Job new-job" })).toBeInTheDocument();
  expect(announcements()).toHaveTextContent("Retry started");
});

it("never renders the previous job's transcript rows under a newly selected job", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  api.getJobs.mockResolvedValue(jobsPage(["old", "other"]));
  api.getJobOutput.mockImplementation((id: string, after = 0) =>
    Promise.resolve({
      events: after === 0 ? [{ kind: "future.kind", data: { text: `${id} row` } }] : [],
      next: 1,
      has_more: false,
      available: true,
      state: "running",
      terminal: false,
    }),
  );
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: /other/ }));
  await settle();
  expect(screen.getByText("other row")).toBeInTheDocument();
  api.getJobOutput.mockImplementation(() => new Promise(() => {}));
  transcriptRenders.length = 0;
  fireEvent.click(screen.getByRole("button", { name: /old/ }));
  await settle();
  const underOld = transcriptRenders.filter((render) => render.path.endsWith("/old"));
  expect(underOld.length).toBeGreaterThan(0);
  for (const render of underOld) expect(render.texts).not.toContain("other row");
  expect(screen.queryByText("other row")).not.toBeInTheDocument();
});

it("never shows the previous job's run statistics under a newly selected job", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  api.getJobs.mockResolvedValue(jobsPage(["old", "other"]));
  const tools = ["a", "b", "c"].map((entity_id) => ({ attempt: 1, kind: "tool.started", entity_id, data: { tool: "Bash" } }));
  api.getJobOutput.mockImplementation((id: string, after = 0) =>
    Promise.resolve({ events: id === "other" && after === 0 ? tools : [], next: id === "other" ? 3 : 0, has_more: false, available: true, state: "running", terminal: false }),
  );
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: /other/ }));
  await settle();
  expect(within(screen.getByRole("region", { name: "Job progress" })).getByText("Tools").nextSibling).toHaveTextContent("3");
  api.getJobOutput.mockImplementation(() => new Promise(() => {}));
  fireEvent.click(screen.getByRole("button", { name: /old/ }));
  await settle();
  expect(within(screen.getByRole("region", { name: "Job progress" })).getByText("Tools").nextSibling).toHaveTextContent("0");
});

it("never shows the previous job's output status, loading flag, or error under a newly selected job", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  api.getJobs.mockResolvedValue(jobsPage(["old", "other"]));
  api.getJobOutput.mockResolvedValue({ events: [], next: 0, has_more: false, available: false, state: "running", terminal: false });
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: /other/ }));
  await settle();
  expect(detailRenders.some((r) => r.path.endsWith("/other") && (r.status as { available?: boolean } | null)?.available === false)).toBe(true);
  api.getJobOutput.mockImplementation(() => new Promise(() => {}));
  detailRenders.length = 0;
  fireEvent.click(screen.getByRole("button", { name: /old/ }));
  await settle();
  const underOld = detailRenders.filter((r) => r.path.endsWith("/old"));
  expect(underOld.length).toBeGreaterThan(0);
  for (const render of underOld) {
    expect(render.status).toBeNull();
    expect(render.error).toBeNull();
    expect(render.loading).toBe(true);
  }
});

it("clears the previous announcement when the user selects another job", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  api.getJobs.mockResolvedValue(jobsPage(["old", "other"]));
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Cancel job" }));
  fireEvent.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  await settle();
  expect(announcements()).toHaveTextContent("Cancellation requested");
  fireEvent.click(screen.getByRole("button", { name: /other/ }));
  await settle();
  expect(announcements()).toBeEmptyDOMElement();
});

it("stops polling the detail of a terminal job but keeps polling the list", async () => {
  renderApp();
  await settle();
  await settle(60_000);
  expect(api.getJob).toHaveBeenCalledTimes(1);
  expect(api.getJobs.mock.calls.length).toBeGreaterThanOrEqual(3);
});

it("keeps polling the detail of a running job", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  renderApp();
  await settle();
  await settle(60_000);
  expect(api.getJob.mock.calls.length).toBeGreaterThanOrEqual(3);
});

it("keeps the last good detail and an open answer draft when a later refresh fails", async () => {
  const pending = { question_id: "q1", text: "Proceed?" };
  api.getJob.mockResolvedValueOnce(detailOf("old", "running", pending)).mockRejectedValue(new DashboardApiError("server down", 500, "http_error"));
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Answer question" }));
  fireEvent.change(screen.getByLabelText("Your answer"), { target: { value: "Keep this" } });
  await settle(30_000);
  expect(api.getJob.mock.calls.length).toBeGreaterThanOrEqual(2);
  // The open modal dialog hides the page from the accessibility tree, so query by text.
  expect(screen.getByText("Job old")).toBeInTheDocument();
  expect(screen.getByLabelText("Your answer")).toHaveValue("Keep this");
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  expect(screen.getByText(/Refreshing failed: server down/)).toBeInTheDocument();
});

it("shows a replacement error when the first detail load fails", async () => {
  api.getJob.mockRejectedValue(new DashboardApiError("server down", 500, "server_error"));
  renderApp();
  await settle();
  expect(screen.getByRole("alert")).toHaveTextContent("server down");
  expect(screen.queryByRole("heading", { name: /Job old/ })).not.toBeInTheDocument();
});

it("clears the selection, keeps filters, announces not found, and stops output polling when detail 404s", async () => {
  api.getJob.mockRejectedValue(new DashboardApiError("Job not found", 404, "unknown_job"));
  history.replaceState({}, "", "/dashboard/jobs/old?state=running&q=needle");
  const pushSpy = vi.spyOn(history, "pushState");
  const replaceSpy = vi.spyOn(history, "replaceState");
  renderApp();
  await settle();

  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("?state=running&q=needle");
  expect(pushSpy).not.toHaveBeenCalled();
  expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/jobs?state=running&q=needle");
  expect(announcements()).toHaveTextContent("Job not found");
  expect(screen.getByText("Select a job to view its details.")).toBeInTheDocument();

  const outputCalls = api.getJobOutput.mock.calls.length;
  await settle(5000);
  expect(api.getJobOutput.mock.calls.length).toBe(outputCalls);
});

it("announces list warning only when error becomes non-null and does not overwrite subsequent action announcements on repeated failed polls", async () => {
  api.getJobs.mockResolvedValueOnce(jobsPage(["old"])).mockImplementation(() => Promise.reject(new DashboardApiError("list offline", 500, "error")));
  renderApp();
  await settle();

  expect(announcements()).toHaveTextContent("");

  // First failed poll at 30s
  await settle(30_000);
  expect(announcements()).toHaveTextContent("list offline");

  // User action announces something
  fireEvent.click(screen.getByRole("button", { name: "Retry job" }));
  await settle();
  expect(announcements()).toHaveTextContent("Retry started");

  // Next failed poll after 5s backoff keeps the action announcement
  await settle(6000);
  expect(api.getJobs.mock.calls.length).toBeGreaterThanOrEqual(3);
  expect(announcements()).toHaveTextContent("Retry started");
});

it("opens the deep-linked tab and falls back to transcript for an invalid one", async () => {
  history.replaceState({}, "", "/dashboard/jobs/old?tab=result");
  renderApp();
  await settle();
  expect(screen.getByRole("tab", { name: "Result" })).toHaveAttribute("aria-selected", "true");
  cleanup();
  history.replaceState({}, "", "/dashboard/jobs/old?tab=nope");
  renderApp();
  await settle();
  expect(screen.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");
});

it("changes tabs with replaceState, keeps filters, does not refetch output, and follows popstate", async () => {
  mockMotion({ transitions: false });
  renderApp();
  await settle();
  const outputCalls = api.getJobOutput.mock.calls.length;
  const length = history.length;
  fireEvent.click(screen.getByRole("tab", { name: "Prompt" }));
  expect(location.search).toBe("?state=running&q=needle&tab=prompt");
  expect(history.length).toBe(length);
  expect(screen.getByRole("tab", { name: "Prompt" })).toHaveAttribute("aria-selected", "true");
  expect(api.getJobOutput.mock.calls.length).toBe(outputCalls);
  history.replaceState({}, "", "/dashboard/jobs/old?tab=metadata");
  act(() => window.dispatchEvent(new PopStateEvent("popstate")));
  expect(screen.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");
  vi.unstubAllGlobals();
});

it("starts a view transition on job and tab changes but not on polls", async () => {
  const start = mockMotion();
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  api.getJobs.mockResolvedValue(jobsPage(["old", "other"]));
  renderApp();
  await settle();
  await settle(3000);
  expect(start).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("tab", { name: "Result" }));
  expect(start).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole("button", { name: /other/ }));
  expect(start).toHaveBeenCalledTimes(2);
  await settle(3000);
  expect(start).toHaveBeenCalledTimes(2);
  vi.unstubAllGlobals();
});

it("starts no view transition under reduced motion or without startViewTransition", async () => {
  const start = mockMotion({ reduced: true });
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("tab", { name: "Result" }));
  expect(start).not.toHaveBeenCalled();
  expect(screen.getByRole("tab", { name: "Result" })).toHaveAttribute("aria-selected", "true");
  cleanup();
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/jobs/old");
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("tab", { name: "Result" }));
  expect(screen.getByRole("tab", { name: "Result" })).toHaveAttribute("aria-selected", "true");
  vi.unstubAllGlobals();
});

it("refetches the open job when the server signals a change", async () => {
  const sources: { onmessage: ((event: { data: string }) => void) | null }[] = [];
  vi.stubGlobal(
    "EventSource",
    class {
      onopen = null;
      onmessage: ((event: { data: string }) => void) | null = null;
      onerror = null;
      readyState = 1;
      constructor(public url: string) {
        sources.push(this);
      }
      close() {}
    },
  );
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running")));
  renderApp();
  await settle();
  expect(sources).toHaveLength(1);
  const before = api.getJob.mock.calls.length;
  await act(async () => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "old", kind: "terminal" }) }));
  await settle();
  expect(api.getJob.mock.calls.length).toBeGreaterThan(before);
});

it("switches between repo and project query parameters without sending both together", async () => {
  const choose = (option: HTMLElement) => {
    fireEvent.pointerDown(option);
    fireEvent.mouseDown(option);
    fireEvent.pointerUp(option);
    fireEvent.mouseUp(option);
    fireEvent.click(option);
  };
  const pageWithRepos = {
    jobs: [],
    next_cursor: null,
    options: {
      states: [],
      projects: [
        { id: "p-main", root: "/work/refract" },
        { id: "p-feat", root: "/work/refract/.claude/worktrees/feat" },
      ],
      repos: [
        {
          root: "/work/refract",
          worktrees: [
            { project_id: "p-main", root: "/work/refract", branch: "main", removed: false },
            { project_id: "p-feat", root: "/work/refract/.claude/worktrees/feat", branch: "feat/ui", removed: false },
          ],
        },
      ],
      agents: [],
      targets: [],
    },
  } as unknown as JobPage;
  api.getJobs.mockResolvedValue(pageWithRepos);
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  api.getJobs.mockClear();
  fireEvent.click(screen.getByRole("combobox", { name: "Filter by repository" }));
  await settle(300);
  choose(screen.getByRole("option", { name: "/work/refract" }));
  await settle();

  expect(location.search).toBe("?repo=%2Fwork%2Frefract");
  expect(api.getJobs).toHaveBeenCalledTimes(1);
  expect(api.getJobs).toHaveBeenLastCalledWith({ repo: "/work/refract" }, expect.any(AbortSignal));

  api.getJobs.mockClear();
  fireEvent.click(screen.getByRole("combobox", { name: "Filter by repository" }));
  await settle(300);
  choose(screen.getByRole("option", { name: "feat/ui" }));
  await settle();

  expect(location.search).toBe("?project=p-feat");
  expect(api.getJobs).toHaveBeenCalledTimes(1);
  expect(api.getJobs).toHaveBeenLastCalledWith({ project: "p-feat" }, expect.any(AbortSignal));
});

it("uses a fixed 100dvh frame on the Jobs route and keeps normal document scroll on Overview, Insights, Targets, and Usage", async () => {
  history.replaceState({}, "", "/dashboard/jobs");
  const { container } = renderApp();
  await settle();

  const shell = container.firstElementChild as HTMLElement;
  expect(shell).toHaveClass("flex", "h-dvh", "flex-col", "overflow-y-auto");
  expect(shell).not.toHaveClass("min-h-screen");
  expect(shell).not.toHaveClass("overflow-hidden");

  const main = screen.getByRole("main");
  expect(main).toHaveClass("flex-1", "min-h-0");
  expect(screen.getByRole("heading", { level: 1, name: "Refract dashboard" }).closest("header")).toHaveClass("shrink-0");

  for (const path of ["/dashboard/", "/dashboard/insights", "/dashboard/targets", "/dashboard/usage"]) {
    cleanup();
    queryClient = createTestQueryClient();
    history.replaceState({}, "", path);
    const rendered = renderApp();
    await settle();
    const otherShell = rendered.container.firstElementChild as HTMLElement;
    expect(otherShell).toHaveClass("min-h-screen");
    expect(otherShell).not.toHaveClass("h-dvh");
    expect(otherShell).not.toHaveClass("overflow-y-auto");
    expect(otherShell).not.toHaveClass("overflow-hidden");
  }
});

it("shows the update banner on every view, shares one 300 s poll without depending on overview, and persists dismissal across views", async () => {
  mockMotion({ transitions: false });
  api.getUpdate.mockResolvedValue({ update_available: true, latest_version: "4.2.0" });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  const expectedText = "Refract 4.2.0 is available. Run: refract update";
  expect(api.getUpdate).toHaveBeenCalledTimes(1);
  expect(api.getOverview).not.toHaveBeenCalled();
  const updateRegion = screen.getByRole("region", { name: "Update available" });
  expect(updateRegion.tagName).toBe("SECTION");
  expect(updateRegion).toHaveTextContent(expectedText);
  expect(updateRegion).toHaveClass("shrink-0");
  expect(screen.getAllByRole("banner").every((el) => el !== updateRegion && !el.contains(updateRegion))).toBe(true);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  const nav = screen.getByRole("navigation", { name: "Views" });
  for (const label of ["Overview", "Insights", "Targets", "Usage"]) {
    fireEvent.click(within(nav).getByRole("link", { name: label }));
    await settle();
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent(expectedText);
  }
  expect(api.getUpdate).toHaveBeenCalledTimes(1);

  await settle(299_999);
  expect(api.getUpdate).toHaveBeenCalledTimes(1);

  await settle(1);
  expect(api.getUpdate).toHaveBeenCalledTimes(2);

  fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
  expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();

  fireEvent.click(within(nav).getByRole("link", { name: "Jobs" }));
  await settle();
  expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();
});
