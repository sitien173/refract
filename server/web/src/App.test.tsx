import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { DashboardApiError, type JobPage } from "./api";
import { deferred, settle } from "./test/async";
import { mockMotion } from "./test/motion";
import { createQueryWrapper, createTestQueryClient } from "./test/query";

const api = vi.hoisted(() => ({
  getJobs: vi.fn(),
  getJob: vi.fn(),
  getJobOutput: vi.fn(),
  getCards: vi.fn(),
  getCard: vi.fn(),
  moveCard: vi.fn(),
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
const jobsPage = (ids: string[], next_cursor: string | null = null) =>
  ({ jobs: ids.map((id) => ({ id, state: "queued", session: id })), next_cursor, options }) as unknown as JobPage;
const detailOf = (id: string, state = "failed", pending_question: unknown = null) => ({
  id,
  state,
  prompt: "p",
  result: { text: "r" },
  pending_question,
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
  api.getCards.mockResolvedValue({ cards: [], truncated: false, options: { projects: [] } });
  api.getCard.mockResolvedValue({ card: {}, moves: [], jobs: [] });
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

it("renders shell landmarks with sidebar navigation, theme toggle, list region, and detail region", async () => {
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  const sidebar = screen.getByRole("complementary", { name: "Sidebar" });
  const nav = within(sidebar).getByRole("navigation", { name: "Views" });
  expect(within(nav).getByRole("link", { name: "Live" })).toHaveAttribute("href", "/dashboard/");
  expect(within(nav).getByRole("link", { name: "Jobs" })).toHaveAttribute("href", "/dashboard/jobs");
  expect(within(nav).getByRole("link", { name: "Board" })).toHaveAttribute("href", "/dashboard/board");

  const header = screen.getByRole("banner");
  expect(within(header).getByRole("heading", { level: 1, name: "Jobs" })).toBeInTheDocument();
  expect(within(header).getByRole("group", { name: "Theme" })).toBeInTheDocument();

  const main = screen.getByRole("main");
  expect(within(main).getByRole("region", { name: "Job list" })).toBeInTheDocument();
  expect(within(main).getByRole("region", { name: "Job detail" })).toBeInTheDocument();
});

it("rewrites filtered /dashboard/?job=<id>&state=running bookmarks to /dashboard/jobs and opens that job", async () => {
  history.replaceState({}, "", "/dashboard/?job=old&state=running");
  const replaceSpy = vi.spyOn(history, "replaceState");
  const pushSpy = vi.spyOn(history, "pushState");
  renderApp();
  await settle();

  expect(replaceSpy).toHaveBeenCalledWith(expect.anything(), "", "/dashboard/jobs?job=old&state=running");
  expect(pushSpy).not.toHaveBeenCalled();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("?job=old&state=running");
  expect(screen.getByRole("heading", { level: 1, name: "Jobs" })).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "Job old" })).toBeInTheDocument();
  expect(api.getJobs).toHaveBeenCalledWith({ state: "running" }, expect.any(AbortSignal));
});

it("shows sidebar navigation links with aria-current on Live, Jobs, and Board and opens Live on /dashboard/ and unknown paths", async () => {
  history.replaceState({}, "", "/dashboard/");
  renderApp();
  await settle();
  expect(screen.getByRole("heading", { level: 1, name: "Live" })).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Live" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current");
  expect(screen.getByRole("link", { name: "Board" })).not.toHaveAttribute("aria-current");
  expect(api.getJobs).toHaveBeenCalledWith({ active: "1", limit: "200" }, expect.any(AbortSignal));
  expect(screen.queryByRole("link", { name: "Console" })).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Targets" })).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Insights" })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("link", { name: "Board" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/board");
  expect(screen.getByRole("heading", { level: 1, name: "Board" })).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Board" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("link", { name: "Live" })).not.toHaveAttribute("aria-current");
  expect(within(screen.getByRole("banner")).getByRole("group", { name: "Theme" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("link", { name: "Live" }));
  await settle();
  expect(location.pathname).toBe("/dashboard/");
  expect(screen.getByRole("heading", { level: 1, name: "Live" })).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Live" })).toHaveAttribute("aria-current", "page");

  cleanup();
  history.replaceState({}, "", "/dashboard/targets");
  renderApp();
  await settle();
  expect(screen.getByRole("heading", { level: 1, name: "Live" })).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Live" })).toHaveAttribute("aria-current", "page");

  cleanup();
  history.replaceState({}, "", "/dashboard/jobs/old");
  renderApp();
  await settle();
  expect(screen.getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("link", { name: "Live" })).not.toHaveAttribute("aria-current");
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
  fireEvent.change(screen.getByRole("textbox", { name: "Search jobs" }), { target: { value: "fresh" } });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await settle();
  expect(screen.getByRole("button", { name: /fresh-job/ })).toBeInTheDocument();
  await act(async () => late.resolve(jobsPage(["stale-job"], "stale-cursor")));
  await settle();
  expect(screen.queryByRole("button", { name: /stale-job/ })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Load more jobs" })).not.toBeInTheDocument();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(location.search).toBe("?q=fresh");
});

it("makes no job-list request when visiting the board view", async () => {
  history.replaceState({}, "", "/dashboard/board");
  renderApp();
  await settle();
  expect(api.getJobs).not.toHaveBeenCalled();
});

it("shows correct column counts for cards returned by getCards in multiple states", async () => {
  api.getCards.mockResolvedValue({
    cards: [
      {
        id: "c1",
        project_id: "p1",
        project_root: "/repo",
        title: "Card 1",
        state: "todo",
        job_ids: [],
        created_at: "2026-11-08T01:00:00Z",
        updated_at: "2026-11-08T01:00:00Z",
      },
      {
        id: "c2",
        project_id: "p1",
        project_root: "/repo",
        title: "Card 2",
        state: "in_progress",
        job_ids: [],
        created_at: "2026-11-08T02:00:00Z",
        updated_at: "2026-11-08T02:00:00Z",
      },
      {
        id: "c3",
        project_id: "p1",
        project_root: "/repo",
        title: "Card 3",
        state: "in_progress",
        job_ids: [],
        created_at: "2026-11-08T03:00:00Z",
        updated_at: "2026-11-08T03:00:00Z",
      },
    ],
    truncated: false,
    options: { projects: [{ id: "p1", root: "/repo" }] },
  });
  history.replaceState({}, "", "/dashboard/board");
  renderApp();
  await settle();

  expect(screen.getByRole("heading", { level: 2, name: /TODO\s*1/ })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: /IN PROGRESS\s*2/ })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: /IN REVIEW\s*0/ })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: /DONE\s*0/ })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: /CANCELLED\s*0/ })).toBeInTheDocument();
});

it("keeps a failed answer draft and refetches a stale pending question", async () => {
  const pending = { question_id: "q1", text: "Proceed?" };
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id, "running", pending)));
  api.postJobAction.mockRejectedValue(new DashboardApiError("Question expired", 409, "invalid_state"));
  history.replaceState({}, "", "/dashboard/jobs/old");
  renderApp();
  await settle();
  fireEvent.click(screen.getByRole("button", { name: "Answer question" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Your answer" }), { target: { value: "Keep this" } });
  const callsBefore = api.getJob.mock.calls.length;
  fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
  await settle();
  expect(screen.getByRole("alert")).toHaveTextContent("Question expired");
  expect(screen.getByRole("textbox", { name: "Your answer" })).toHaveValue("Keep this");
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  expect(api.getJob.mock.calls.length).toBeGreaterThan(callsBefore);
});

it("restores deep-link filters, selects the retry job, and keeps the retry announcement", async () => {
  renderApp();
  await settle();
  expect(screen.getByRole("heading", { name: "Job old" })).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Search jobs" })).toHaveValue("needle");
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
  const underOld = transcriptRenders.filter((entry) => entry.path.endsWith("/old"));
  expect(underOld.length).toBeGreaterThan(0);
  for (const entry of underOld) expect(entry.texts).not.toContain("other row");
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
  for (const renderEntry of underOld) {
    expect(renderEntry.status).toBeNull();
    expect(renderEntry.error).toBeNull();
    expect(renderEntry.loading).toBe(true);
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
  fireEvent.change(screen.getByRole("textbox", { name: "Your answer" }), { target: { value: "Keep this" } });
  await settle(30_000);
  expect(api.getJob.mock.calls.length).toBeGreaterThanOrEqual(2);
  // The open modal dialog hides the page from the accessibility tree, so query by text.
  expect(screen.getByText("Job old")).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Your answer" })).toHaveValue("Keep this");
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

it("starts a view transition on tab changes but not on row selection or polls", async () => {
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
  expect(start).toHaveBeenCalledTimes(1);
  await settle(3000);
  expect(start).toHaveBeenCalledTimes(1);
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

it("renders card detail in the SplitView pane at wide widths and in CardDialog below 1100 px on /dashboard/board?card=<id>", async () => {
  api.getCards.mockResolvedValue({
    cards: [
      {
        id: "card-1",
        project_id: "p1",
        project_root: "/repo",
        title: "Test Card 1",
        state: "todo",
        job_ids: [],
        created_at: "2026-11-08T00:00:00Z",
        updated_at: "2026-11-08T00:00:00Z",
      },
    ],
    truncated: false,
    options: { projects: [] },
  });
  api.getCard.mockResolvedValue({
    card: {
      id: "card-1",
      project_id: "p1",
      project_root: "/repo",
      title: "Test Card 1",
      state: "todo",
      body: "Card body description",
      job_ids: [],
      created_at: "2026-11-08T00:00:00Z",
      updated_at: "2026-11-08T00:00:00Z",
    },
    moves: [],
    jobs: [],
    next_states: ["in_progress", "cancelled", "archived"],
  });
  history.replaceState({}, "", "/dashboard/board?card=card-1");
  renderApp();
  await settle();
  const detailPane = screen.getByRole("region", { name: "Card detail" });
  expect(detailPane).toBeInTheDocument();
  expect(screen.queryByRole("dialog", { name: "Card detail" })).not.toBeInTheDocument();
  expect(within(detailPane).getByRole("heading", { level: 2, name: "Test Card 1" })).toBeInTheDocument();

  api.moveCard.mockResolvedValue({ card: {}, moved: true });
  const cardsBefore = api.getCards.mock.calls.length;
  fireEvent.click(within(detailPane).getByRole("button", { name: "ARCHIVED" }));
  await settle();
  expect(api.moveCard).toHaveBeenCalledWith("card-1", "archived");
  expect(api.getCards.mock.calls.length).toBeGreaterThan(cardsBefore);

  api.moveCard.mockRejectedValue(new DashboardApiError("cannot move from todo to done; current state todo", 409, "invalid_state"));
  fireEvent.click(within(detailPane).getByRole("button", { name: "CANCELLED" }));
  await settle();
  expect(within(detailPane).getByRole("alert")).toHaveTextContent("cannot move from todo to done");

  cleanup();
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("max-width"),
    media: query,
    addEventListener() {},
    removeEventListener() {},
  }));
  history.replaceState({}, "", "/dashboard/board?card=card-1");
  renderApp();
  await settle();
  expect(screen.getByRole("dialog", { name: "Card detail" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Card detail" })).not.toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: "Test Card 1" })).toBeInTheDocument();
});

it("clears card selection and announces Card not found on 404", async () => {
  api.getCard.mockRejectedValue(new DashboardApiError("Card not found", 404, "unknown_card"));
  history.replaceState({}, "", "/dashboard/board?project=p1&card=missing-card");
  renderApp();
  await settle();
  expect(location.pathname).toBe("/dashboard/board");
  expect(location.search).toBe("?project=p1");
  expect(announcements()).toHaveTextContent("Card not found");
  expect(screen.queryByRole("dialog", { name: "Card detail" })).not.toBeInTheDocument();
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

it("adds one document keydown listener on mount, navigates with g l / g j / g b, and removes the listener on unmount", async () => {
  const addSpy = vi.spyOn(document, "addEventListener");
  const removeSpy = vi.spyOn(document, "removeEventListener");
  history.replaceState({}, "", "/dashboard/jobs");
  const { unmount } = renderApp();
  await settle();

  const keydownAdds = () => addSpy.mock.calls.filter(([type]) => type === "keydown").length;
  const keydownRemoves = () => removeSpy.mock.calls.filter(([type]) => type === "keydown").length;
  expect(keydownAdds()).toBe(1);
  expect(keydownRemoves()).toBe(0);

  fireEvent.keyDown(document, { key: "g" });
  fireEvent.keyDown(document, { key: "b" });
  await settle();
  expect(location.pathname).toBe("/dashboard/board");
  expect(screen.getByRole("heading", { level: 1, name: "Board" })).toBeInTheDocument();
  expect(keydownAdds()).toBe(1);

  fireEvent.keyDown(document, { key: "g" });
  fireEvent.keyDown(document, { key: "l" });
  await settle();
  expect(location.pathname).toBe("/dashboard/");
  expect(screen.getByRole("heading", { level: 1, name: "Live" })).toBeInTheDocument();

  fireEvent.keyDown(document, { key: "g" });
  fireEvent.keyDown(document, { key: "j" });
  await settle();
  expect(location.pathname).toBe("/dashboard/jobs");
  expect(keydownAdds()).toBe(1);

  unmount();
  expect(keydownRemoves()).toBe(1);
});

it("opens the keyboard shortcuts dialog on ? and via the sidebar button, traps focus, and returns focus on Escape", async () => {
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  const jobsLink = screen.getByRole("link", { name: "Jobs" });
  jobsLink.focus();
  expect(jobsLink).toHaveFocus();

  fireEvent.keyDown(document, { key: "?" });
  await settle(20);
  const dialog = screen.getByRole("dialog", { name: "Keyboard shortcuts" });
  expect(dialog).toBeInTheDocument();
  expect(dialog.contains(document.activeElement)).toBe(true);

  // While open, background navigation keys are ignored.
  fireEvent.keyDown(document, { key: "g" });
  fireEvent.keyDown(document, { key: "b" });
  expect(location.pathname).toBe("/dashboard/jobs");

  fireEvent.keyDown(document.activeElement ?? dialog, { key: "Escape" });
  await settle(20);
  expect(screen.queryByRole("dialog", { name: "Keyboard shortcuts" })).not.toBeInTheDocument();
  expect(jobsLink).toHaveFocus();

  fireEvent.click(screen.getByRole("button", { name: "Keyboard shortcuts" }));
  await settle();
  expect(screen.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeInTheDocument();
});

it("opens the command palette on Ctrl+K and Cmd+K, ignores Ctrl+K in text fields, switches theme, and shows No job matches this ID", async () => {
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
  history.replaceState({}, "", "/dashboard/jobs");
  api.getJob.mockImplementation((id: string) => {
    if (id === "missing-id") return Promise.reject(new DashboardApiError("Job not found", 404, "unknown_job"));
    return Promise.resolve(detailOf(id));
  });
  api.getCards.mockResolvedValue({
    cards: [
      {
        id: "c-palette",
        project_id: "p1",
        project_root: "/repo",
        title: "Palette Target Card",
        state: "todo",
        job_ids: [],
        created_at: "2026-12-06T00:00:00Z",
        updated_at: "2026-12-06T01:00:00Z",
      },
    ],
    truncated: false,
    options: { projects: [{ id: "p1", root: "/repo" }] },
  });

  renderApp();
  await settle();

  // Ctrl+K inside the search input must not open the palette or cancel browser shortcuts.
  const search = screen.getByRole("textbox", { name: "Search jobs" });
  search.focus();
  const inInputCtrlK = new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true, cancelable: true });
  search.dispatchEvent(inInputCtrlK);
  await settle(20);
  expect(inInputCtrlK.defaultPrevented).toBe(false);
  expect(screen.queryByRole("dialog", { name: "Command palette" })).not.toBeInTheDocument();

  // Ctrl+K outside text fields opens the palette, focuses the combobox, and returns focus on Escape.
  const jobsLink = screen.getByRole("link", { name: "Jobs" });
  jobsLink.focus();
  fireEvent.keyDown(document, { key: "k", ctrlKey: true });
  await settle(20);
  const input = screen.getByRole("combobox", { name: "Command palette" });
  expect(input).toHaveFocus();

  // Missing job ID shows the required error and keeps the palette open.
  fireEvent.change(input, { target: { value: "missing-id" } });
  await settle();
  fireEvent.keyDown(input, { key: "Enter" });
  await settle();
  expect(screen.getByRole("alert")).toHaveTextContent("No job matches this ID");
  expect(screen.getByRole("dialog", { name: "Command palette" })).toBeInTheDocument();

  fireEvent.keyDown(input, { key: "Escape" });
  await settle(20);
  expect(screen.queryByRole("dialog", { name: "Command palette" })).not.toBeInTheDocument();
  expect(jobsLink).toHaveFocus();

  // Cmd+K opens the palette and switches theme in sync with ThemeToggle.
  fireEvent.keyDown(document, { key: "k", metaKey: true });
  await settle(20);
  const cmdInput = screen.getByRole("combobox", { name: "Command palette" });
  fireEvent.change(cmdInput, { target: { value: "dark" } });
  await settle();
  fireEvent.keyDown(cmdInput, { key: "Enter" });
  await settle(20);
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");

  // Sidebar button opens the palette and jumps to a card by title.
  fireEvent.click(screen.getByRole("button", { name: "Command palette" }));
  await settle(20);
  const cardInput = screen.getByRole("combobox", { name: "Command palette" });
  fireEvent.change(cardInput, { target: { value: "Palette Target" } });
  await settle();
  fireEvent.keyDown(cardInput, { key: "Enter" });
  await settle(20);
  expect(location.pathname).toBe("/dashboard/board");
  expect(location.search).toBe("?project=p1&card=c-palette");
});

it("syncs CommandPalette and ThemeToggle through ThemeProvider even when localStorage throws, with no synthetic StorageEvent", async () => {
  vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
    throw new DOMException("Access denied", "SecurityError");
  });
  const dispatchSpy = vi.spyOn(window, "dispatchEvent");
  history.replaceState({}, "", "/dashboard/jobs");
  renderApp();
  await settle();

  expect(screen.getByRole("button", { name: "System" })).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(document, { key: "k", ctrlKey: true });
  await settle(20);
  const input = screen.getByRole("combobox", { name: "Command palette" });
  fireEvent.change(input, { target: { value: "dark" } });
  await settle();
  fireEvent.keyDown(input, { key: "Enter" });
  await settle(20);

  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");
  expect(dispatchSpy.mock.calls.some(([event]) => event instanceof StorageEvent)).toBe(false);
});

it("supports Board keyboard navigation, Enter to open in detail pane, and m move menu on the single App key listener", async () => {
  const addSpy = vi.spyOn(document, "addEventListener");
  api.getCards.mockResolvedValue({
    cards: [
      {
        id: "card-k1",
        project_id: "p1",
        project_root: "/repo",
        title: "Keyboard Card One",
        state: "todo",
        job_ids: [],
        created_at: "2026-11-08T00:00:00Z",
        updated_at: "2026-11-08T00:00:00Z",
        next_states: ["in_progress", "cancelled", "archived"],
      },
      {
        id: "card-k2",
        project_id: "p1",
        project_root: "/repo",
        title: "Keyboard Card Two",
        state: "in_progress",
        job_ids: [],
        created_at: "2026-11-08T01:00:00Z",
        updated_at: "2026-11-08T01:00:00Z",
        next_states: ["in_review", "cancelled"],
      },
    ],
    truncated: false,
    options: { projects: [{ id: "p1", root: "/repo" }] },
  });
  api.getCard.mockImplementation((id: string) =>
    Promise.resolve({
      card: {
        id,
        project_id: "p1",
        project_root: "/repo",
        title: id === "card-k2" ? "Keyboard Card Two" : "Keyboard Card One",
        state: id === "card-k2" ? "in_progress" : "todo",
        body: "Card body",
        job_ids: [],
        created_at: "2026-11-08T00:00:00Z",
        updated_at: "2026-11-08T01:00:00Z",
      },
      moves: [],
      jobs: [],
      next_states: id === "card-k2" ? ["in_review", "cancelled"] : ["in_progress", "cancelled", "archived"],
    }),
  );
  api.moveCard.mockResolvedValue({ card: {}, moved: true });

  history.replaceState({}, "", "/dashboard/board");
  renderApp();
  await settle();

  expect(addSpy.mock.calls.filter(([type]) => type === "keydown")).toHaveLength(1);

  fireEvent.keyDown(document, { key: "j" });
  expect(screen.getByRole("link", { name: /Keyboard Card One/ })).toHaveAttribute("data-selected", "true");
  fireEvent.keyDown(document, { key: "l" });
  expect(screen.getByRole("link", { name: /Keyboard Card Two/ })).toHaveAttribute("data-selected", "true");

  fireEvent.keyDown(document, { key: "Enter" });
  await settle();
  expect(location.search).toBe("?card=card-k2");
  const detailPane = screen.getByRole("region", { name: "Card detail" });
  expect(within(detailPane).getByRole("heading", { level: 2, name: "Keyboard Card Two" })).toBeInTheDocument();

  fireEvent.keyDown(document, { key: "m" });
  await settle(20);
  const menu = screen.getByRole("menu", { name: "Move card" });
  expect(
    within(menu)
      .getAllByRole("menuitem")
      .map((m) => m.textContent),
  ).toEqual(["IN REVIEW", "CANCELLED"]);
  fireEvent.click(within(menu).getByRole("menuitem", { name: "IN REVIEW" }));
  await settle();
  expect(api.moveCard).toHaveBeenCalledWith("card-k2", "in_review");
});
