import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { DashboardApiError, type JobPage, type Quotas, type Stats } from "./api";
import { deferred, settle } from "./test/async";
import { mockMotion } from "./test/motion";
import { createQueryWrapper, createTestQueryClient } from "./test/query";

const api = vi.hoisted(() => ({
  getJobs: vi.fn(),
  getJob: vi.fn(),
  getJobOutput: vi.fn(),
  postJobAction: vi.fn(),
  submitFromJob: vi.fn(),
  getQuotas: vi.fn(),
  getStats: vi.fn(),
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
const jobsPage = (ids: string[], next_cursor: string | null = null) =>
  ({ jobs: ids.map((id) => ({ id, state: "queued", session: id })), next_cursor, options }) as unknown as JobPage;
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
    { id: "antigravity", label: "Antigravity", status: "unavailable", stale: false, fetched_at: null, hint: "Start Antigravity", windows: [] },
  ],
};
const sampleStats = (days: number): Stats => ({
  days,
  work_delegated: { by_agent: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
  failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
  tokens: {
    by_backend: { claude: { input: 100 * days, uncached_input: 70 * days, output: 50 * days, cache_read: 20 * days, cache_write: 10 * days, jobs: days, cache_hit_ratio: 0.2222 } },
    by_model: { opus: { input: 100 * days, uncached_input: 70 * days, output: 50 * days, cache_read: 20 * days, cache_write: 10 * days, jobs: days, cache_hit_ratio: 0.2222 } },
    by_target: { e2e: { input: 100 * days, uncached_input: 70 * days, output: 50 * days, cache_read: 20 * days, cache_write: 10 * days, jobs: days, cache_hit_ratio: 0.2222 } },
  },
});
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
  api.postJobAction.mockResolvedValue({ job_id: "new-job", state: "queued" });
  api.submitFromJob.mockResolvedValue({ job_id: "new-job", state: "queued", from_job: "old" });
  api.getQuotas.mockResolvedValue(sampleQuotas);
  api.getStats.mockImplementation((days: number) => Promise.resolve(sampleStats(days)));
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
  history.replaceState({}, "", "/dashboard/");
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
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Load more jobs" }));
  fireEvent.change(screen.getByLabelText("Search jobs"), { target: { value: "fresh" } });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await settle();
  expect(screen.getByRole("button", { name: /fresh-job/ })).toBeInTheDocument();
  await act(async () => late.resolve(jobsPage(["stale-job"], "stale-cursor")));
  await settle();
  expect(screen.queryByRole("button", { name: /stale-job/ })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Load more jobs" })).not.toBeInTheDocument();
  expect(location.search).toBe("?q=fresh");
});

it("renders the console heading, dashboard navigation, and quota strip", async () => {
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  expect(screen.getByRole("heading", { level: 1, name: "Refract dashboard" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  const nav = screen.getByRole("navigation", { name: "Dashboard" });
  expect(within(nav).getByRole("link", { name: "Console" })).toHaveAttribute("aria-current", "page");
  expect(within(nav).getByRole("link", { name: "Usage" })).not.toHaveAttribute("aria-current");
  expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
});

it("renders the console view for legacy board, targets, and insights paths", async () => {
  for (const path of ["/dashboard/board", "/dashboard/board?card=card-1", "/dashboard/targets", "/dashboard/insights"]) {
    cleanup();
    queryClient = createTestQueryClient();
    api.getJobs.mockClear();
    history.replaceState({}, "", path);
    renderApp();
    await settle();
    expect(screen.getByRole("heading", { level: 1, name: "Refract dashboard" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Views" })).not.toBeInTheDocument();
    expect(within(screen.getByRole("navigation", { name: "Dashboard" })).getByRole("link", { name: "Console" })).toHaveAttribute("aria-current", "page");
    expect(api.getJobs).toHaveBeenCalled();
  }
});

it("navigates between Console and Usage views and keeps the header quota strip", async () => {
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();

  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();

  const nav = screen.getByRole("navigation", { name: "Dashboard" });
  fireEvent.click(within(nav).getByRole("link", { name: "Usage" }));
  await settle();

  expect(location.pathname).toBe("/dashboard/usage");
  expect(screen.getByRole("region", { name: "Usage" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
  expect(within(nav).getByRole("link", { name: "Usage" })).toHaveAttribute("aria-current", "page");
  expect(api.getStats).toHaveBeenCalledWith(7, expect.any(Number), expect.any(AbortSignal));

  fireEvent.click(within(nav).getByRole("link", { name: "Console" }));
  await settle();

  expect(location.pathname).toBe("/dashboard/");
  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  expect(within(nav).getByRole("link", { name: "Console" })).toHaveAttribute("aria-current", "page");

  history.replaceState({}, "", "/dashboard/usage?days=365");
  act(() => window.dispatchEvent(new PopStateEvent("popstate")));
  await settle();
  expect(screen.getByRole("region", { name: "Usage" })).toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "Time window" })).toHaveTextContent("365 days");
  expect(api.getStats).toHaveBeenLastCalledWith(365, expect.any(Number), expect.any(AbortSignal));
});

it("opens /dashboard/usage?days=30 with the 30-day window selected", async () => {
  history.replaceState({}, "", "/dashboard/usage?days=30");
  renderApp();
  await settle();

  expect(screen.getByRole("region", { name: "Usage" })).toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "Time window" })).toHaveTextContent("30 days");
  expect(api.getStats).toHaveBeenCalledWith(30, expect.any(Number), expect.any(AbortSignal));
  expect(api.getJob).not.toHaveBeenCalled();
  expect(api.getJobOutput).not.toHaveBeenCalled();
});

it("shares one quota query across Console and Usage with one poll per 60 s", async () => {
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(20_000);
  fireEvent.click(within(screen.getByRole("navigation", { name: "Dashboard" })).getByRole("link", { name: "Usage" }));
  await settle();
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(39_999);
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(1);
  expect(api.getQuotas).toHaveBeenCalledTimes(2);

  await settle(20_000);
  expect(api.getQuotas).toHaveBeenCalledTimes(2);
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
  expect(screen.getByLabelText("Search jobs")).toHaveValue("needle");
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

  expect(location.pathname).toBe("/dashboard/");
  expect(location.search).toBe("?state=running&q=needle");
  expect(pushSpy).not.toHaveBeenCalled();
  expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/?state=running&q=needle");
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
