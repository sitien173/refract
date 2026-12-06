import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DashboardApiError, type JobPage, type JobSummary } from "../api";
import { settle } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { LiveView } from "./LiveView";

const api = vi.hoisted(() => ({
  getJobs: vi.fn(),
  getJob: vi.fn(),
  getJobOutput: vi.fn(),
  postJobAction: vi.fn(),
  submitFromJob: vi.fn(),
}));
vi.mock("../api", async (importOriginal) => ({ ...(await importOriginal<typeof import("../api")>()), ...api }));

const options = { states: ["queued", "running"], projects: [], agents: ["adviser"], targets: ["local"] };

const makeSummary = (overrides: Partial<JobSummary> & { id: string }): JobSummary => ({
  state: "running",
  project_id: "p1",
  project_root: "/repo/alpha",
  agent: "adviser",
  profile: "default",
  target: "local",
  session: overrides.id,
  from_job: "",
  failure_kind: null,
  created_at: "2026-12-06T10:00:00Z",
  updated_at: "2026-12-06T10:00:00Z",
  ...overrides,
});

const livePage = (jobs: JobSummary[]): JobPage => ({
  jobs,
  next_cursor: null,
  options,
});

const detailOf = (id: string, state = "running", pending_question: { question_id: string; text: string } | null = null) => ({
  id,
  state,
  project_id: "p1",
  project_root: "/repo/alpha",
  agent: "adviser",
  profile: "default",
  target: "local",
  session: id,
  from_job: "",
  failure_kind: null,
  created_at: "2026-12-06T10:00:00Z",
  updated_at: "2026-12-06T10:00:00Z",
  started_at: "2026-12-06T10:00:01Z",
  finished_at: null,
  prompt: "live prompt",
  result: { text: "live result", error: null, failure_kind: null, model: null, duration_ms: null, tokens: {} },
  pending_question,
});

beforeEach(() => {
  vi.useFakeTimers();
  history.replaceState({}, "", "/dashboard/");
  api.getJobs.mockResolvedValue(livePage([makeSummary({ id: "live-1", state: "running" })]));
  api.getJob.mockImplementation((id: string) => Promise.resolve(detailOf(id)));
  api.getJobOutput.mockResolvedValue({ events: [], next: 0, has_more: false, available: true, state: "running", terminal: false });
  api.postJobAction.mockResolvedValue({ job_id: "live-1", state: "running" });
  api.submitFromJob.mockResolvedValue({ job_id: "live-retry", state: "queued", from_job: "live-1" });
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
  vi.clearAllMocks();
});

it("renders Live landmarks, fetches active=1&limit=200, filters out terminal rows from an old daemon, and sorts waiting then running then queued newest-first across projects", async () => {
  api.getJobs.mockResolvedValue(
    livePage([
      makeSummary({ id: "done-1", state: "succeeded", project_root: "/repo/a", created_at: "2026-12-06T12:00:00Z", has_pending_question: true }),
      makeSummary({ id: "fail-1", state: "failed", project_root: "/repo/a", created_at: "2026-12-06T11:59:00Z" }),
      makeSummary({ id: "queued-old", state: "queued", project_root: "/repo/a", created_at: "2026-12-06T10:01:00Z" }),
      makeSummary({ id: "queued-new", state: "queued", project_root: "/repo/b", created_at: "2026-12-06T10:04:00Z" }),
      makeSummary({ id: "run-old", state: "running", project_root: "/repo/a", created_at: "2026-12-06T10:02:00Z" }),
      makeSummary({ id: "run-new", state: "running", project_root: "/repo/b", created_at: "2026-12-06T10:05:00Z" }),
      makeSummary({ id: "ask-old", state: "running", project_root: "/repo/a", created_at: "2026-12-06T10:03:00Z", has_pending_question: true }),
      makeSummary({ id: "ask-new", state: "running", project_root: "/repo/b", created_at: "2026-12-06T10:06:00Z", has_pending_question: true }),
    ]),
  );

  const wrapper = createQueryWrapper(createTestQueryClient());
  render(<LiveView jobId={null} tab="transcript" onNavigate={vi.fn()} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  expect(api.getJobs).toHaveBeenCalledWith({ active: "1", limit: "200" }, expect.any(AbortSignal));
  expect(screen.getByRole("region", { name: "Live" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job list" })).toBeInTheDocument();
  expect(screen.getByRole("separator", { name: "Resize job list and detail" })).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job detail" })).toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toBeInTheDocument();

  const nav = screen.getByRole("navigation", { name: "Live jobs" });
  const buttons = within(nav).getAllByRole("button");
  expect(buttons).toHaveLength(6);
  expect(buttons.map((el) => el.textContent)).toEqual([
    expect.stringContaining("ask-new"),
    expect.stringContaining("ask-old"),
    expect.stringContaining("run-new"),
    expect.stringContaining("run-old"),
    expect.stringContaining("queued-new"),
    expect.stringContaining("queued-old"),
  ]);
  expect(within(buttons[0]).getByText("Waiting")).toBeVisible();
  expect(within(buttons[1]).getByText("Waiting")).toBeVisible();
  expect(within(buttons[2]).queryByText("Waiting")).not.toBeInTheDocument();
});

it("keeps an ended job open in the Live detail pane after it leaves the Live list on refetch", async () => {
  const queryClient = createTestQueryClient();
  api.getJobs
    .mockResolvedValueOnce(livePage([makeSummary({ id: "live-ending", state: "running" }), makeSummary({ id: "live-stay", state: "queued" })]))
    .mockResolvedValueOnce(livePage([makeSummary({ id: "live-stay", state: "queued" })]));
  api.getJob.mockResolvedValueOnce(detailOf("live-ending", "running")).mockResolvedValueOnce(detailOf("live-ending", "succeeded"));

  const onNavigate = vi.fn();
  history.replaceState({}, "", "/dashboard/?job=live-ending");
  render(<LiveView jobId="live-ending" tab="transcript" onNavigate={onNavigate} onTabChange={vi.fn()} />, { wrapper: createQueryWrapper(queryClient) });
  await settle();

  expect(screen.getByRole("button", { name: /live-ending/ })).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "Job live-ending" })).toBeInTheDocument();

  await act(async () => {
    await queryClient.invalidateQueries({ queryKey: ["jobs"] });
    await queryClient.invalidateQueries({ queryKey: ["job", "live-ending"] });
  });
  await settle();

  expect(screen.queryByRole("button", { name: /live-ending/ })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: /live-stay/ })).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "Job live-ending" })).toBeInTheDocument();
  expect(within(screen.getByRole("region", { name: "Job detail" })).getByText("succeeded")).toBeInTheDocument();
  expect(onNavigate).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole("button", { name: /live-stay/ }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/?job=live-stay");
});

it("uses replaceState for j/k navigation, pushes history on click, supports Enter, 1-4, c, r, a, and ignores /", async () => {
  api.getJobs.mockResolvedValue(
    livePage([
      makeSummary({ id: "live-a", state: "running", created_at: "2026-12-06T10:02:00Z", has_pending_question: true }),
      makeSummary({ id: "live-b", state: "queued", created_at: "2026-12-06T10:01:00Z" }),
    ]),
  );
  const pending = { question_id: "q-live", text: "Continue live job?" };
  api.getJob.mockImplementation((id: string) => {
    if (id === "live-a") return Promise.resolve(detailOf(id, "running", pending));
    if (id === "live-ended") return Promise.resolve(detailOf(id, "succeeded"));
    return Promise.resolve(detailOf(id, "queued"));
  });

  const onNavigate = vi.fn();
  const onTabChange = vi.fn();
  const wrapper = createQueryWrapper(createTestQueryClient());
  const { rerender } = render(<LiveView jobId={null} tab="transcript" onNavigate={onNavigate} onTabChange={onTabChange} />, { wrapper });
  await settle();

  fireEvent.click(screen.getByRole("button", { name: /live-a/ }));
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/?job=live-a");

  fireEvent.keyDown(document, { key: "j" });
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/?job=live-a", { replace: true });

  rerender(<LiveView jobId="live-a" tab="transcript" onNavigate={onNavigate} onTabChange={onTabChange} />);
  await settle();

  fireEvent.keyDown(document, { key: "j" });
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/?job=live-b", { replace: true });

  rerender(<LiveView jobId="live-b" tab="transcript" onNavigate={onNavigate} onTabChange={onTabChange} />);
  await settle();

  fireEvent.keyDown(document, { key: "k" });
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/?job=live-a", { replace: true });

  rerender(<LiveView jobId="live-a" tab="transcript" onNavigate={onNavigate} onTabChange={onTabChange} />);
  await settle();

  fireEvent.keyDown(document, { key: "Enter" });
  expect(screen.getByRole("region", { name: "Job detail" })).toHaveFocus();

  fireEvent.keyDown(document, { key: "2" });
  fireEvent.keyDown(document, { key: "3" });
  fireEvent.keyDown(document, { key: "4" });
  fireEvent.keyDown(document, { key: "1" });
  expect(onTabChange.mock.calls.map(([value]) => value)).toEqual(["prompt", "result", "metadata", "transcript"]);

  // / is not a Live shortcut
  const slash = new KeyboardEvent("keydown", { key: "/", bubbles: true, cancelable: true });
  document.dispatchEvent(slash);
  expect(slash.defaultPrevented).toBe(false);

  // c opens cancel confirmation dialog
  fireEvent.keyDown(document, { key: "c" });
  await settle();
  expect(screen.getByRole("alertdialog")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Keep job" }));
  await settle();

  // a opens answer dialog
  fireEvent.keyDown(document, { key: "a" });
  await settle();
  expect(screen.getByRole("dialog", { name: "Answer question" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Close" }));
  await settle();

  // r on a running job announces disallowed; on an ended job submits retry and navigates in Live
  fireEvent.keyDown(document, { key: "r" });
  expect(api.submitFromJob).not.toHaveBeenCalled();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent(/Cannot retry/i);

  rerender(<LiveView jobId="live-ended" tab="transcript" onNavigate={onNavigate} onTabChange={onTabChange} />);
  await settle();
  fireEvent.keyDown(document, { key: "r" });
  await settle();
  expect(api.submitFromJob).toHaveBeenCalledWith("live-ended");
  expect(onNavigate).toHaveBeenLastCalledWith("/dashboard/?job=live-retry");
});

it("clears selection to /dashboard/ on 404 and covers the list below 1100 px with Back and Esc", async () => {
  api.getJob.mockRejectedValueOnce(new DashboardApiError("Job not found", 404, "unknown_job"));
  const onNavigate = vi.fn();
  history.replaceState({}, "", "/dashboard/?job=missing-live");
  const wrapper = createQueryWrapper(createTestQueryClient());
  const { unmount } = render(<LiveView jobId="missing-live" tab="transcript" onNavigate={onNavigate} onTabChange={vi.fn()} />, { wrapper });
  await settle();

  expect(onNavigate).toHaveBeenCalledWith("/dashboard/", { replace: true });
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent("Job not found");
  unmount();

  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(max-width: 1099px)",
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  onNavigate.mockClear();
  history.replaceState({}, "", "/dashboard/?job=live-1");
  render(<LiveView jobId="live-1" tab="transcript" onNavigate={onNavigate} onTabChange={vi.fn()} />, { wrapper: createQueryWrapper(createTestQueryClient()) });
  await settle();

  expect(screen.getByRole("heading", { name: "Job live-1" })).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job list" })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Back to live" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/");

  act(() => {
    fireEvent.keyDown(document, { key: "Escape" });
  });
  expect(onNavigate).toHaveBeenCalledTimes(2);
});
