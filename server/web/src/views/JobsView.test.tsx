import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DashboardApiError, type JobPage } from "../api";
import { settle } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { JobsView } from "./JobsView";

const api = vi.hoisted(() => ({
  getJobs: vi.fn(),
  getJob: vi.fn(),
  getJobOutput: vi.fn(),
  postJobAction: vi.fn(),
  submitFromJob: vi.fn(),
}));
vi.mock("../api", async (importOriginal) => ({ ...(await importOriginal<typeof import("../api")>()), ...api }));

const options = { states: ["running", "succeeded"], projects: [], agents: ["consult"], targets: ["local"] };
const jobsPage = (ids: string[], next_cursor: string | null = null) =>
  ({
    jobs: ids.map((id) => ({
      id,
      state: "running",
      project_id: "p1",
      project_root: "/repo/app",
      agent: "consult",
      profile: "default",
      target: "local",
      session: id,
      from_job: "",
      failure_kind: null,
      created_at: "2026-11-08T11:00:00Z",
      updated_at: "2026-11-08T11:55:00Z",
    })),
    next_cursor,
    options,
  }) as unknown as JobPage;

const detailOf = (id: string, state = "running") => ({
  id,
  state,
  project_id: "p1",
  project_root: "/repo/app",
  agent: "consult",
  profile: "default",
  target: "local",
  session: id,
  from_job: "",
  failure_kind: null,
  created_at: "2026-11-08T11:00:00Z",
  updated_at: "2026-11-08T11:55:00Z",
  started_at: "2026-11-08T11:00:01Z",
  finished_at: null,
  prompt: "p",
  result: { text: "r", error: null, failure_kind: null, model: null, duration_ms: null, tokens: {} },
  pending_question: null,
});

beforeEach(() => {
  vi.useFakeTimers();
  history.replaceState({}, "", "/dashboard/jobs");
  api.getJobs.mockResolvedValue(jobsPage(["job-1"]));
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id)));
  api.getJobOutput.mockResolvedValue({ events: [], next: 0, has_more: false, available: true, state: "running", terminal: false });
  api.postJobAction.mockResolvedValue({ job_id: "job-1", state: "running" });
  api.submitFromJob.mockResolvedValue({ job_id: "job-2", state: "queued", from_job: "job-1" });
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
  vi.clearAllMocks();
});

it("renders job list and detail regions, jobs navigation, resizable split pane, and announcements region", async () => {
  const wrapper = createQueryWrapper(createTestQueryClient());
  render(<JobsView jobId={null} filters={{}} tab="transcript" onNavigate={vi.fn()} onFilter={vi.fn()} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  expect(screen.getByRole("region", { name: "Jobs" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job list" })).toBeInTheDocument();
  expect(screen.getByRole("navigation", { name: "Jobs" })).toBeInTheDocument();
  expect(screen.getByRole("separator", { name: "Resize job list and detail" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job detail" })).toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toBeInTheDocument();
});

it("loads job pages and detail on its own and navigates on row click", async () => {
  const onNavigate = vi.fn();
  history.replaceState({}, "", "/dashboard/jobs?state=running");
  const wrapper = createQueryWrapper(createTestQueryClient());
  render(<JobsView jobId="job-1" filters={{ state: "running" }} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  expect(screen.getByRole("heading", { name: "Job job-1" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^consult · job-1/ }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-1?state=running");
});

it("covers the list below 1100 px when a job is open and returns to the list on Back or Escape", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(max-width: 1099px)",
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  const onNavigate = vi.fn();
  history.replaceState({}, "", "/dashboard/jobs/job-1?state=running");
  const wrapper = createQueryWrapper(createTestQueryClient());
  render(<JobsView jobId="job-1" filters={{ state: "running" }} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  expect(screen.getByRole("heading", { name: "Job job-1" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job list" })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Back to jobs" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=running");

  act(() => {
    fireEvent.keyDown(document, { key: "Escape" });
  });
  expect(onNavigate).toHaveBeenCalledTimes(2);
});

it("clears the selection to /dashboard/jobs and announces Job not found on 404", async () => {
  api.getJob.mockRejectedValue(new DashboardApiError("Job not found", 404, "unknown_job"));
  const onNavigate = vi.fn();
  history.replaceState({}, "", "/dashboard/jobs/missing?state=running");
  const wrapper = createQueryWrapper(createTestQueryClient());
  render(<JobsView jobId="missing" filters={{ state: "running" }} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=running", { replace: true });
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent("Job not found");
});

it("navigates job rows with j and k in visual order, moves focus to detail on Enter, and focuses search on /", async () => {
  api.getJobs.mockResolvedValue({
    jobs: [
      {
        id: "job-a1",
        state: "running",
        project_id: "p1",
        project_root: "/repo/alpha",
        agent: "consult",
        profile: "default",
        target: "local",
        session: "job-a1",
        from_job: "",
        failure_kind: null,
        created_at: "2026-11-08T11:00:00Z",
        updated_at: "2026-11-08T11:55:00Z",
      },
      {
        id: "job-b1",
        state: "running",
        project_id: "p2",
        project_root: "/repo/beta",
        agent: "consult",
        profile: "default",
        target: "local",
        session: "job-b1",
        from_job: "",
        failure_kind: null,
        created_at: "2026-11-08T11:00:00Z",
        updated_at: "2026-11-08T11:54:00Z",
      },
      {
        id: "job-a2",
        state: "succeeded",
        project_id: "p1",
        project_root: "/repo/alpha",
        agent: "consult",
        profile: "default",
        target: "local",
        session: "job-a2",
        from_job: "",
        failure_kind: null,
        created_at: "2026-11-08T11:00:00Z",
        updated_at: "2026-11-08T11:53:00Z",
      },
    ],
    next_cursor: null,
    options,
  } as unknown as JobPage);

  const onNavigate = vi.fn();
  const wrapper = createQueryWrapper(createTestQueryClient());
  const { rerender } = render(<JobsView jobId={null} filters={{}} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  fireEvent.keyDown(document, { key: "j" });
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/jobs/job-a1", { replace: true });

  rerender(<JobsView jobId="job-a1" filters={{}} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={vi.fn()} />);
  await settle();

  // Visual project grouping places job-a2 right after job-a1 under /repo/alpha, before job-b1 under /repo/beta.
  fireEvent.keyDown(document, { key: "j" });
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/jobs/job-a2", { replace: true });

  rerender(<JobsView jobId="job-a2" filters={{}} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={vi.fn()} />);
  await settle();

  fireEvent.keyDown(document, { key: "k" });
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/jobs/job-a1", { replace: true });

  fireEvent.keyDown(document, { key: "Enter" });
  expect(screen.getByRole("region", { name: "Job detail" })).toHaveFocus();

  const slash = new KeyboardEvent("keydown", { key: "/", bubbles: true, cancelable: true });
  document.dispatchEvent(slash);
  expect(slash.defaultPrevented).toBe(true);
  expect(screen.getByRole("textbox", { name: "Search jobs" })).toHaveFocus();
});

it("switches tabs with 1-4, opens cancel confirmation on c, retries on r, opens answer on a, and announces disallowed actions", async () => {
  const onTabChange = vi.fn();
  const onNavigate = vi.fn();
  const pending = { question_id: "q1", text: "Deploy now?" };
  api.getJob.mockImplementation((id: string) => {
    if (id === "job-running") return Promise.resolve({ ...detailOf(id, "running"), pending_question: pending });
    if (id === "job-done") return Promise.resolve(detailOf(id, "succeeded"));
    return Promise.resolve(detailOf(id, "running"));
  });

  const wrapper = createQueryWrapper(createTestQueryClient());
  const { rerender } = render(<JobsView jobId="job-running" filters={{}} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={onTabChange} />, { wrapper });
  await settle();

  fireEvent.keyDown(document, { key: "2" });
  fireEvent.keyDown(document, { key: "3" });
  fireEvent.keyDown(document, { key: "4" });
  fireEvent.keyDown(document, { key: "1" });
  expect(onTabChange.mock.calls.map(([value]) => value)).toEqual(["prompt", "result", "metadata", "transcript"]);

  // r is disallowed on a running job -> nothing submitted, screen reader announcement explains why.
  fireEvent.keyDown(document, { key: "r" });
  expect(api.submitFromJob).not.toHaveBeenCalled();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent(/Cannot retry/i);

  // c opens the existing cancel AlertDialog rather than cancelling directly.
  fireEvent.keyDown(document, { key: "c" });
  await settle();
  expect(screen.getByRole("alertdialog")).toBeInTheDocument();
  expect(api.postJobAction).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  await settle();
  expect(api.postJobAction).toHaveBeenCalledWith("job-running", "cancel", {});

  // a opens the existing answer Dialog for a pending question.
  fireEvent.keyDown(document, { key: "a" });
  await settle();
  expect(screen.getByRole("dialog", { name: "Answer question" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Close" }));
  await settle();

  // Switch to a finished job without a pending question.
  rerender(<JobsView jobId="job-done" filters={{}} tab="transcript" onNavigate={onNavigate} onFilter={vi.fn()} onTabChange={onTabChange} />);
  await settle();

  fireEvent.keyDown(document, { key: "c" });
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent(/Cannot cancel/i);

  fireEvent.keyDown(document, { key: "a" });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent(/No pending question/i);

  fireEvent.keyDown(document, { key: "r" });
  await settle();
  expect(api.submitFromJob).toHaveBeenCalledWith("job-done");
});

it("ignores bindings while typing in the search field or answer input while keeping JobFilters Enter search", async () => {
  const onFilter = vi.fn();
  const onTabChange = vi.fn();
  const pending = { question_id: "q1", text: "Deploy now?" };
  api.getJob.mockResolvedValue({ ...detailOf("job-1", "running"), pending_question: pending });

  const wrapper = createQueryWrapper(createTestQueryClient());
  render(<JobsView jobId="job-1" filters={{}} tab="transcript" onNavigate={vi.fn()} onFilter={onFilter} onTabChange={onTabChange} />, { wrapper });
  await settle();

  const search = screen.getByRole("textbox", { name: "Search jobs" });
  search.focus();
  fireEvent.change(search, { target: { value: "cra1" } });
  for (const key of ["c", "r", "a", "1", "j"]) {
    fireEvent.keyDown(search, { key });
  }
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(onTabChange).not.toHaveBeenCalled();

  fireEvent.keyDown(search, { key: "Enter" });
  expect(onFilter).toHaveBeenCalledWith("q", "cra1");

  search.blur();
  fireEvent.keyDown(document, { key: "a" });
  await settle();
  const answerInput = screen.getByRole("textbox", { name: "Your answer" });
  answerInput.focus();
  fireEvent.keyDown(answerInput, { key: "c" });
  fireEvent.keyDown(answerInput, { key: "2" });
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(onTabChange).not.toHaveBeenCalled();
});
