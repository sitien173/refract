import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { type BoardDetail, type BoardSummary, DashboardApiError, type JobPage, type Overview, type Quotas } from "./api";
import { deferred, settle } from "./test/async";
import { mockMotion } from "./test/motion";
import { createQueryWrapper, createTestQueryClient } from "./test/query";

const api = vi.hoisted(() => ({
  getJobs: vi.fn(),
  getJob: vi.fn(),
  getJobOutput: vi.fn(),
  getOverview: vi.fn(),
  getQuotas: vi.fn(),
  getBoards: vi.fn(),
  getBoard: vi.fn(),
  getMemory: vi.fn(),
  getUpdate: vi.fn(),
  getSession: vi.fn(),
  getSessionAsks: vi.fn(),
  login: vi.fn(),
  logout: vi.fn(),
  postJobAction: vi.fn(),
  submitFromJob: vi.fn(),
  dismissJob: vi.fn(),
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
const sampleBoards: BoardSummary[] = [
  { id: "b2", project: "/work/web", slug: "redesign", status: "active", current_phase: 2, updated_at: "2026-12-08T09:00:00Z" },
  { id: "b1", project: "/work/api", slug: "swarm", status: "done", current_phase: null, updated_at: "2026-12-08T09:00:00Z" },
];
const sampleBoardDetail: BoardDetail = {
  board: { ...sampleBoards[1], revision: 4, state: { next_action: "Review phase 2" }, phases: [], claims: {}, created_at: "2026-12-08T08:00:00Z" },
  checkpoints: [],
  posts: [],
  next_after: 0,
};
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
  api.getSessionAsks.mockResolvedValue({ items: [] });
  api.getQuotas.mockResolvedValue(sampleQuotas);
  api.getBoards.mockResolvedValue({ boards: sampleBoards });
  api.getBoard.mockResolvedValue(sampleBoardDetail);
  api.getMemory.mockResolvedValue({ scopes: [] });
  api.getUpdate.mockResolvedValue({ update_available: false, latest_version: null });
  api.getSession.mockResolvedValue({ login_required: false, authenticated: false });
  api.postJobAction.mockResolvedValue({ job_id: "new-job", state: "queued" });
  api.submitFromJob.mockResolvedValue({ job_id: "new-job", state: "queued", from_job: "old" });
  api.dismissJob.mockResolvedValue({ job_id: "old", dismissed: true });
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
  expect(screen.getByRole("button", { name: /fresh-jo/ })).toBeInTheDocument();
  await act(async () => late.resolve(jobsPage(["stale-job"], "stale-cursor")));
  await settle();
  expect(screen.queryByRole("button", { name: /stale-job/ })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Load more jobs" })).not.toBeInTheDocument();
  expect(location.search).toBe("?q=fresh");
});

it("renders OverviewView on /dashboard/ without running the job list query, loads the overview and the boards, and refreshes them from the event stream", async () => {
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
  // The Overview view and the attention count each read the overview.
  expect(api.getOverview).toHaveBeenCalledTimes(2);
  expect(api.getBoards).toHaveBeenCalledTimes(1);
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  const nav = screen.getByRole("navigation", { name: "Views" });
  const navBar = nav.closest("header") as HTMLElement;
  expect(within(nav).getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  expect(within(nav).getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current");
  expect(
    within(nav)
      .getAllByRole("link")
      .map((link) => link.textContent),
  ).toEqual(["Overview", "Jobs", "Boards", "Memory"]);
  expect(screen.queryByRole("navigation", { name: "Dashboard" })).not.toBeInTheDocument();
  expect(within(navBar).getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
  expect(within(within(navBar).getByRole("region", { name: "Quota summary" })).queryByRole("link")).not.toBeInTheDocument();

  const boards = screen.getByRole("region", { name: "Open boards" });
  expect(within(boards).queryByRole("link", { name: "swarm" })).not.toBeInTheDocument();
  expect(within(boards).getByRole("link", { name: "redesign" })).toHaveAttribute("href", "/dashboard/boards/b2");
  for (const name of ["Status", "Quotas", "Jobs", "Tokens", "Failover", "Sessions", "Targets"]) {
    expect(screen.queryByRole("region", { name })).not.toBeInTheDocument();
  }
  expect(screen.queryByRole("group", { name: "Time range" })).not.toBeInTheDocument();

  // A live step frame refreshes the overview immediately without starting a View Transition.
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j1", kind: "steps" }) }));
  await settle();
  expect(api.getOverview).toHaveBeenCalledTimes(3);
  expect(api.getBoards).toHaveBeenCalledTimes(1);
  expect(start).not.toHaveBeenCalled();

  // A board frame refreshes the board list.
  act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "", kind: "board" }) }));
  await settle();
  expect(api.getBoards).toHaveBeenCalledTimes(2);
  expect(api.getOverview).toHaveBeenCalledTimes(3);

  // Clicking View console navigates with a View Transition to the filtered console.
  fireEvent.click(within(screen.getByRole("region", { name: "Now running" })).getByRole("link", { name: "View console" }));
  await settle();
  expect(start).toHaveBeenCalledTimes(1);
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("?state=running");
  expect(api.getJobs).toHaveBeenCalled();
});

it("ignores a leftover ?days= parameter on /dashboard/ and stays on Overview", async () => {
  history.replaceState({}, "", "/dashboard/?days=30");
  renderApp();
  await settle();

  expect(location.pathname).toBe("/dashboard/");
  expect(screen.getByRole("heading", { level: 1, name: "Overview" })).toBeInTheDocument();
  expect(screen.queryByRole("group", { name: "Time range" })).not.toBeInTheDocument();
  expect(api.getJobs).not.toHaveBeenCalled();
});

it("renders the Boards page on /dashboard/boards without a redirect, with the sidebar beside it", async () => {
  for (const path of ["/dashboard/boards", "/dashboard/boards/"]) {
    cleanup();
    queryClient = createTestQueryClient();
    history.replaceState({}, "", path);
    renderApp();
    await settle();
    expect(location.pathname).toBe(path);
    expect(screen.getByRole("heading", { level: 1, name: "Boards" })).toBeInTheDocument();
    expect(screen.queryByRole("heading", { level: 1, name: "Overview" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Done \(1\)/ })).toBeInTheDocument();
    const nav = screen.getByRole("navigation", { name: "Views" });
    expect(within(nav).getByRole("link", { name: "Boards" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("banner").parentElement).toHaveClass("lg:pl-56");
    expect(screen.getByRole("button", { name: "Open command palette" })).toBeInTheDocument();
  }
});

it("opens a board page from the Overview list, marks Boards current, and links back to /dashboard/", async () => {
  api.getBoards.mockResolvedValue({ boards: sampleBoards.map((board) => ({ ...board, status: "active" })) });
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();

  fireEvent.click(within(screen.getByRole("region", { name: "Open boards" })).getByRole("link", { name: "swarm" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/boards/b1");
  expect(api.getBoard).toHaveBeenCalledWith("b1", expect.any(AbortSignal));
  expect(screen.getByRole("heading", { level: 1, name: "swarm" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Open boards" })).not.toBeInTheDocument();
  const nav = screen.getByRole("navigation", { name: "Views" });
  expect(within(nav).getByRole("link", { name: "Boards" })).toHaveAttribute("aria-current", "page");
  expect(within(nav).getByRole("link", { name: "Overview" })).not.toHaveAttribute("aria-current");

  fireEvent.click(screen.getByRole("main").querySelector('a[href="/dashboard/"]') as HTMLElement);
  await settle();
  expect(location.pathname).toBe("/dashboard/");
  expect(screen.getByRole("region", { name: "Open boards" })).toBeInTheDocument();
});

it("opens a board page on a direct load without redirecting", async () => {
  history.replaceState({}, "", "/dashboard/boards/b1");
  renderApp();
  await settle();
  expect(location.pathname).toBe("/dashboard/boards/b1");
  expect(screen.getByRole("heading", { level: 1, name: "swarm" })).toBeInTheDocument();
});

it("opens the Memory page from the navigation and reads the memory only there", async () => {
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  expect(api.getMemory).not.toHaveBeenCalled();
  fireEvent.click(within(screen.getByRole("navigation", { name: "Views" })).getByRole("link", { name: "Memory" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/memory");
  expect(screen.getByRole("heading", { level: 1, name: "Memory" })).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Memory" })).toHaveAttribute("aria-current", "page");
  expect(api.getMemory).toHaveBeenCalledTimes(1);
});

it("links the job detail to its board when the slug and the repository match one board", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve({ ...detailOf(id), session: "swarm:phase:2", project_root: "/work/api-worktree" }));
  api.getJobs.mockResolvedValue({
    jobs: [{ id: "j1", state: "failed", session: "swarm:phase:2", project_root: "/work/api-worktree", repo_root: "/work/api" }],
    next_cursor: null,
  } as unknown as JobPage);
  history.replaceState({}, "", "/dashboard/jobs/j1");
  renderApp();
  await settle();
  expect(screen.getByRole("link", { name: "Open board" })).toHaveAttribute("href", "/dashboard/boards/b1");
});

it("links a worktree job to its board when the loaded job list does not hold the job", async () => {
  api.getJob.mockImplementation((id: string) => Promise.resolve({ ...detailOf(id), session: "swarm:phase:2", project_root: "/work/api-worktree", repo_root: "/work/api" }));
  api.getJobs.mockResolvedValue(jobsPage(["another-job"]));
  history.replaceState({}, "", "/dashboard/jobs/j1");
  renderApp();
  await settle();
  expect(screen.getByRole("link", { name: "Open board" })).toHaveAttribute("href", "/dashboard/boards/b1");
});

const pressK = (target: Element = document.body, modifier: "ctrlKey" | "metaKey" = "ctrlKey") => fireEvent.keyDown(target, { key: "k", [modifier]: true });

it("opens one command palette with Ctrl+K or Cmd+K, lists the loaded jobs, and navigates from it", async () => {
  api.getJobs.mockResolvedValue(jobsPage(["loaded-job"]));
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(screen.queryByRole("dialog")).toBeNull();
  // fireEvent returns false when the handler called preventDefault.
  expect(pressK()).toBe(false);
  await settle();
  expect(pressK(screen.getByRole("combobox", { name: /Search pages/ }))).toBe(false);
  await settle();
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
  fireEvent.change(screen.getByRole("combobox", { name: /Search pages/ }), { target: { value: "loaded" } });
  expect(screen.getByRole("option", { name: /loaded-j/ })).toBeInTheDocument();
  fireEvent.change(screen.getByRole("combobox", { name: /Search pages/ }), { target: { value: "boards" } });
  fireEvent.keyDown(screen.getByRole("combobox", { name: /Search pages/ }), { key: "Enter" });
  await settle();
  expect(location.pathname).toBe("/dashboard/boards");
  expect(screen.queryByRole("dialog")).toBeNull();

  // The jobs stay in the client cache after the Jobs page closes.
  expect(pressK(document.body, "metaKey")).toBe(false);
  await settle();
  fireEvent.change(screen.getByRole("combobox", { name: /Search pages/ }), { target: { value: "loaded" } });
  expect(screen.getByRole("option", { name: /loaded-j/ })).toBeInTheDocument();
  expect(api.postJobAction).not.toHaveBeenCalled();
});

it("leaves Ctrl+K alone in a field, and opens the palette from the trigger with the focus back on close", async () => {
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(pressK(screen.getByLabelText("Search"))).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  const trigger = screen.getByRole("button", { name: "Open command palette" });
  trigger.focus();
  fireEvent.click(trigger);
  await settle();
  fireEvent.keyDown(screen.getByRole("combobox", { name: /Search pages/ }), { key: "Escape" });
  await settle();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(trigger).toHaveFocus();
});

it("has no palette binding on the login page", async () => {
  api.getSession.mockResolvedValue({ login_required: true, authenticated: false });
  renderApp();
  await settle();
  expect(pressK()).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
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
  // Only the attention count reads the overview here.
  expect(api.getOverview).toHaveBeenCalledTimes(1);
  expect(api.getJobs).toHaveBeenCalledWith({ state: "failed", q: "boom" }, expect.any(AbortSignal));
});

it("renders the console heading, region, view navigation, and success token dot on console routes", async () => {
  api.getJobs.mockResolvedValue(jobsPage(["done-job"], null, "succeeded"));
  for (const path of ["/dashboard/jobs", "/dashboard/jobs/"]) {
    cleanup();
    queryClient = createTestQueryClient();
    api.getOverview.mockClear();
    history.replaceState({}, "", path);
    renderApp();
    await settle();
    expect(screen.getByRole("heading", { level: 1, name: "Jobs" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
    const nav = screen.getByRole("navigation", { name: "Views" });
    expect(within(nav).getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
    expect(within(nav).getByRole("link", { name: "Overview" })).not.toHaveAttribute("aria-current");
    expect(
      within(nav)
        .getAllByRole("link")
        .map((link) => link.textContent),
    ).toEqual(["Overview", "Jobs", "Boards", "Memory"]);
    expect(screen.queryByRole("navigation", { name: "Dashboard" })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
    expect(screen.getByRole("status", { name: "Live updates" })).toHaveTextContent("Reconnecting");
    expect(api.getOverview).toHaveBeenCalledTimes(1);

    const jobButton = screen.getByRole("button", { name: /done-job/ });
    expect(jobButton.querySelector(".bg-success")).not.toBeNull();
    expect(jobButton.innerHTML).not.toContain("#34c759");
  }
});

it("opens Overview and replaces the URL for the removed Insights, Targets, and Usage paths", async () => {
  for (const path of ["/dashboard/insights?days=30", "/dashboard/insights", "/dashboard/targets", "/dashboard/targets/", "/dashboard/usage", "/dashboard/usage/"]) {
    cleanup();
    queryClient = createTestQueryClient();
    api.getJobs.mockClear();
    history.replaceState({}, "", path);
    const replaceSpy = vi.spyOn(history, "replaceState");
    renderApp();
    await settle();
    expect(location.pathname).toBe("/dashboard/");
    expect(location.search).toBe("");
    expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/");
    expect(screen.getByRole("heading", { level: 1, name: "Overview" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Open boards" })).toBeInTheDocument();
    for (const name of ["Targets", "Quotas"]) {
      expect(screen.queryByRole("region", { name })).not.toBeInTheDocument();
    }
    const nav = screen.getByRole("navigation", { name: "Views" });
    expect(
      within(nav)
        .getAllByRole("link")
        .map((link) => link.textContent),
    ).toEqual(["Overview", "Jobs", "Boards", "Memory"]);
    expect(within(nav).getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("region", { name: "Quota summary" })).toBeInTheDocument();
    expect(api.getJobs).not.toHaveBeenCalled();
    replaceSpy.mockRestore();
  }
});

it("shares one quota query across views with one poll per 300 s", async () => {
  mockMotion({ transitions: false });
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  const nav = screen.getByRole("navigation", { name: "Views" });
  await settle(20_000);
  fireEvent.click(within(nav).getByRole("link", { name: "Jobs" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(279_999);
  expect(api.getQuotas).toHaveBeenCalledTimes(1);

  await settle(1);
  expect(api.getQuotas).toHaveBeenCalledTimes(2);

  fireEvent.click(within(nav).getByRole("link", { name: "Overview" }));
  await settle(20_000);
  expect(location.pathname).toBe("/dashboard/");
  expect(api.getQuotas).toHaveBeenCalledTimes(2);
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

it("polls the boards every 30 s on Overview, keeps the last good boards with an error, and keeps polling them on Jobs for the sidebar", async () => {
  api.getBoards
    .mockResolvedValueOnce({ boards: sampleBoards.map((board) => ({ ...board, status: "active" })) })
    .mockRejectedValue(new DashboardApiError("Boards unavailable", 500, "http_error"));
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();

  const boards = screen.getByRole("region", { name: "Open boards" });
  expect(within(boards).getByRole("link", { name: "swarm" })).toBeInTheDocument();
  expect(api.getBoards).toHaveBeenCalledTimes(1);

  await settle(30_000);
  expect(api.getBoards).toHaveBeenCalledTimes(2);
  expect(within(boards).getByRole("alert")).toHaveTextContent("Boards unavailable");
  expect(within(boards).getByRole("link", { name: "swarm" })).toBeInTheDocument();

  const nav = screen.getByRole("navigation", { name: "Views" });
  fireEvent.click(within(nav).getByRole("link", { name: "Jobs" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  const boardsCallsBefore = api.getBoards.mock.calls.length;
  await settle(60_000);
  expect(api.getBoards.mock.calls.length).toBeGreaterThan(boardsCallsBefore);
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
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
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
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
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

it("uses a fixed 100dvh frame on the Jobs route and keeps normal document scroll on Overview", async () => {
  history.replaceState({}, "", "/dashboard/jobs");
  const { container } = renderApp();
  await settle();

  const shell = container.firstElementChild as HTMLElement;
  expect(shell).toHaveClass("flex", "h-dvh", "flex-col", "overflow-y-auto");
  expect(shell).not.toHaveClass("min-h-screen");
  expect(shell).not.toHaveClass("overflow-hidden");

  const main = screen.getByRole("main");
  expect(main).toHaveClass("flex-1", "min-h-0");
  expect(screen.getByRole("heading", { level: 1, name: "Jobs" }).closest("header")).toHaveClass("shrink-0");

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
  // Only the attention count reads the overview on Jobs.
  expect(api.getOverview).toHaveBeenCalledTimes(1);
  const updateRegion = screen.getByRole("region", { name: "Update available" });
  expect(updateRegion.tagName).toBe("SECTION");
  expect(updateRegion).toHaveTextContent(expectedText);
  expect(updateRegion).toHaveClass("shrink-0");
  expect(screen.getAllByRole("banner").every((el) => el !== updateRegion && !el.contains(updateRegion))).toBe(true);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  const nav = screen.getByRole("navigation", { name: "Views" });
  for (const label of ["Overview"]) {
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

it("updates URL filters and restarts paging when toggling visibility switches, and clears selection when hidden", async () => {
  api.getJobs.mockImplementation((filters: Record<string, string>) => {
    if (filters.show_dismissed === "1") return Promise.resolve(jobsPage(["j-dismissed", "j-keep"], null, "failed"));
    if (filters.show_removed === "1") return Promise.resolve(jobsPage(["j-removed", "j-keep"], null, "succeeded"));
    return Promise.resolve(jobsPage(["j-keep"], null, "succeeded"));
  });
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "failed")));

  history.replaceState({}, "", "/dashboard/jobs/j-dismissed?show_dismissed=1&cursor=c1");
  renderApp();
  await settle();

  expect(screen.getByRole("heading", { name: "Job j-dismissed" })).toBeInTheDocument();
  expect(screen.getByRole("switch", { name: "Show dismissed" })).toBeChecked();

  // Toggling Show dismissed off restarts paging (drops cursor) and clears selection once the job leaves the list.
  fireEvent.click(screen.getByRole("switch", { name: "Show dismissed" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("");
  expect(screen.getByText("Select a job to view its details.")).toBeInTheDocument();

  // Toggling Show removed worktrees on sets show_removed=1; toggling it off clears a removed selection.
  fireEvent.click(screen.getByRole("switch", { name: "Show removed worktrees" }));
  await settle();
  expect(location.search).toBe("?show_removed=1");
  fireEvent.click(screen.getByRole("button", { name: /j-remove/ }));
  await settle();
  expect(screen.getByRole("heading", { name: "Job j-removed" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("switch", { name: "Show removed worktrees" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("");
});

it("clears selection after dismissing a job when hidden, and keeps direct URLs to dismissed jobs open", async () => {
  let dismissed = false;
  api.getJobs.mockImplementation((filters: Record<string, string>) => {
    if (dismissed && filters.show_dismissed !== "1") {
      return Promise.resolve(jobsPage(["other"], null, "failed"));
    }
    return Promise.resolve(jobsPage(["old", "other"], null, "failed"));
  });
  api.getJob.mockImplementation((id: string) => Promise.resolve({ ...detailOf(id, "failed"), dismissed }));
  api.dismissJob.mockImplementation(async (id: string, next: boolean) => {
    dismissed = next;
    return { job_id: id, dismissed: next };
  });

  // Direct URL to a dismissed job stays open on first load even when not in the default list.
  dismissed = true;
  history.replaceState({}, "", "/dashboard/jobs/old");
  renderApp();
  await settle();
  expect(screen.getByRole("heading", { name: "Job old" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Undismiss" })).toBeInTheDocument();

  // Undismissing keeps it open; then dismissing from the visible list clears selection and keeps the announcement.
  fireEvent.click(screen.getByRole("button", { name: "Undismiss" }));
  await settle();
  expect(announcements()).toHaveTextContent("Job restored");
  expect(screen.getByRole("button", { name: "Dismiss" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(announcements()).toHaveTextContent("Job dismissed");
  expect(screen.getByText("Select a job to view its details.")).toBeInTheDocument();
});

it("keeps a direct URL open after dismissing a job that the list did not show", async () => {
  let dismissed = false;
  api.getJobs.mockImplementation(() => Promise.resolve(jobsPage(dismissed ? ["other", "newer"] : ["other"], null, "failed")));
  api.getJob.mockImplementation((id: string) => Promise.resolve({ ...detailOf(id, "failed"), dismissed }));
  api.dismissJob.mockImplementation(async (id: string, next: boolean) => {
    dismissed = next;
    return { job_id: id, dismissed: next };
  });

  history.replaceState({}, "", "/dashboard/jobs/old");
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  await settle();
  expect(announcements()).toHaveTextContent("Job dismissed");
  expect(location.pathname).toBe("/dashboard/jobs/old");
  expect(screen.getByRole("heading", { name: "Job old" })).toBeInTheDocument();
});

const loginRequiredError = () => new DashboardApiError("Login required", 401, "login_required");
const viewsNav = () => screen.queryByRole("navigation", { name: "Views" });
const logOut = () => screen.queryByRole("button", { name: "Log out" });

it("renders only the login view when the session requires a login", async () => {
  api.getSession.mockResolvedValue({ login_required: true, authenticated: false });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(screen.getByLabelText("MCP token")).toBeInTheDocument();
  expect(viewsNav()).not.toBeInTheDocument();
  expect(logOut()).not.toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job console" })).not.toBeInTheDocument();
  expect(api.getOverview).not.toHaveBeenCalled();
  expect(api.getSessionAsks).not.toHaveBeenCalled();
  expect(document.title).toBe("Refract dashboard");
});

it("shows the dashboard after a correct token and keeps the field and an error after a wrong one", async () => {
  let authenticated = false;
  api.getSession.mockImplementation(() => Promise.resolve({ login_required: true, authenticated }));
  api.login.mockImplementation(async (token: string) => {
    if (token !== "good-token") throw new DashboardApiError("Invalid token", 401, "invalid_token");
    authenticated = true;
  });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  fireEvent.change(screen.getByLabelText("MCP token"), { target: { value: "bad-token" } });
  fireEvent.click(screen.getByRole("button", { name: "Log in" }));
  await settle();
  expect(api.login).toHaveBeenCalledWith("bad-token");
  expect(screen.getByRole("alert")).toHaveTextContent("That token was not accepted");
  expect(screen.getByLabelText("MCP token")).toHaveValue("bad-token");
  expect(viewsNav()).not.toBeInTheDocument();

  fireEvent.change(screen.getByLabelText("MCP token"), { target: { value: "good-token" } });
  fireEvent.click(screen.getByRole("button", { name: "Log in" }));
  await settle();
  expect(api.login).toHaveBeenLastCalledWith("good-token");
  expect(screen.queryByLabelText("MCP token")).not.toBeInTheDocument();
  expect(viewsNav()).toBeInTheDocument();
  expect(logOut()).toBeInTheDocument();
});

it("shows the login view when a query fails with login_required, then the dashboard again after a login", async () => {
  let expired = true;
  api.getJobs.mockImplementation(() => (expired ? Promise.reject(loginRequiredError()) : Promise.resolve(jobsPage(["after-login"]))));
  api.getSession.mockResolvedValue({ login_required: true, authenticated: true });
  api.login.mockImplementation(async () => {
    expired = false;
  });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(screen.getByLabelText("MCP token")).toBeInTheDocument();
  expect(viewsNav()).not.toBeInTheDocument();

  fireEvent.change(screen.getByLabelText("MCP token"), { target: { value: "good-token" } });
  fireEvent.click(screen.getByRole("button", { name: "Log in" }));
  await settle();
  expect(screen.queryByLabelText("MCP token")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: /after-lo/ })).toBeInTheDocument();
});

it("stays on the login view when only the polled boards, asks, and attention queries report the expired session", async () => {
  api.getSession.mockResolvedValue({ login_required: true, authenticated: true });
  history.replaceState({}, "", "/dashboard/boards");
  renderApp();
  await settle();
  expect(viewsNav()).toBeInTheDocument();

  for (const load of [api.getBoards, api.getSessionAsks, api.getOverview]) load.mockImplementation(() => Promise.reject(loginRequiredError()));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  await settle();
  const field = screen.getByLabelText("MCP token");
  fireEvent.change(field, { target: { value: "typed" } });
  const callsBefore = api.getBoards.mock.calls.length;
  await settle();
  await settle();
  expect(screen.getByLabelText("MCP token")).toBe(field);
  expect(field).toHaveValue("typed");
  expect(api.getBoards.mock.calls.length).toBe(callsBefore);
});

it("shows Log out only for an authenticated remote session, and returns to the login view after logging out", async () => {
  let authenticated = true;
  api.getSession.mockImplementation(() => Promise.resolve({ login_required: true, authenticated }));
  api.logout.mockImplementation(async () => {
    authenticated = false;
  });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(logOut()).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Log out" }));
  await settle();
  expect(api.logout).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText("MCP token")).toBeInTheDocument();
  expect(viewsNav()).not.toBeInTheDocument();
});

it("shows neither the login view nor Log out to a loopback client", async () => {
  api.getSession.mockResolvedValue({ login_required: false, authenticated: false });
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(api.getSession).toHaveBeenCalled();
  expect(viewsNav()).toBeInTheDocument();
  expect(logOut()).not.toBeInTheDocument();
  expect(screen.queryByLabelText("MCP token")).not.toBeInTheDocument();
});

it("keeps rendering the dashboard when the session request fails", async () => {
  api.getSession.mockRejectedValue(new DashboardApiError("Not found", 404, "http_error"));
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();
  expect(viewsNav()).toBeInTheDocument();
  expect(logOut()).not.toBeInTheDocument();
});

const oneAsk = {
  items: [{ id: "s", kind: "reply", session_id: "s1", cwd: "/w", questions: [], message: "Reply?", created_at: "2026-12-28T10:00:00Z", deadline_at: "2026-12-28T11:00:00Z" }],
};

function stubEvents() {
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
  return async (kind: string) => {
    act(() => sources[0].onmessage?.({ data: JSON.stringify({ job_id: "j1", kind }) }));
    await settle();
  };
}

it("shows a waiting ask on the Jobs page in the nav and the title, and drops it when it is answered", async () => {
  const emit = stubEvents();
  api.getSessionAsks.mockResolvedValue(oneAsk);
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  const nav = screen.getByRole("navigation", { name: "Views" });
  expect(within(nav).getAllByText("1")[0]).toHaveTextContent("1 waiting");
  expect(document.title).toBe("(1) Refract");
  expect(
    within(nav)
      .getAllByRole("link")
      .map((link) => link.textContent),
  ).toEqual(["Overview", "Jobs", "Boards", "Memory"]);

  expect(api.getOverview).toHaveBeenCalledTimes(1);
  await emit("steps");
  expect(api.getOverview).toHaveBeenCalledTimes(1);
  for (const kind of ["queued", "running", "terminal"]) await emit(kind);
  expect(api.getOverview).toHaveBeenCalledTimes(4);

  api.getSessionAsks.mockResolvedValue({ items: [] });
  await emit("session_question");
  expect(nav).not.toHaveTextContent("waiting");
  expect(document.title).toBe("Refract dashboard");
});

it("renders every page without a count when the attention request fails", async () => {
  api.getSessionAsks.mockResolvedValue(oneAsk);
  api.getOverview.mockRejectedValue(new Error("boom"));
  for (const [path, heading] of [
    ["/dashboard/jobs", "Jobs"],
    ["/dashboard/", "Overview"],
    ["/dashboard/boards/b1", null],
  ] as const) {
    cleanup();
    queryClient = createTestQueryClient();
    history.replaceState({}, "", path);
    renderApp();
    await settle();
    if (heading) expect(screen.getByRole("heading", { level: 1, name: heading })).toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: "Views" })).not.toHaveTextContent("waiting");
    expect(document.title).toBe("Refract dashboard");
  }
});
