import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { BoardCheckpoint, BoardDetail, BoardDiff, BoardPhase, PhaseJournal } from "../api";
import { createQueryWrapper } from "../test/query";
import { BoardsView, type BoardsViewProps } from "./BoardsView";

const AT = "2026-12-19T10:00:00Z";

const phase = (number: number, title: string, status: string): BoardPhase => ({
  number,
  title,
  status,
  files: [],
  depends_on: [],
  base_checkpoint: null,
  impl_checkpoint: null,
  impl_job: null,
  review_job: null,
  updated_at: AT,
});

const checkpoint = (id: string, label: string, phaseNumber: number | null): BoardCheckpoint => ({
  id,
  phase: phaseNumber,
  label,
  manifest_sha: "0".repeat(64),
  files: 1200,
  bytes: 34567,
  created_at: AT,
});

const detail: BoardDetail = {
  board: {
    id: "b1",
    project: "/work/api",
    slug: "swarm",
    status: "active",
    current_phase: 2,
    updated_at: AT,
    revision: 4,
    state: { next_action: "Review phase 2" },
    phases: [phase(1, "Store", "done"), phase(2, "Tools", "running")],
    claims: { "1": ["src/store.py"], "2": ["src/tools", "tests"] },
    created_at: AT,
  },
  checkpoints: [checkpoint("c1", "base", null), checkpoint("c2", "worker", 1)],
  posts: [
    { id: 1, phase: 1, author_kind: "job", author_job_id: "job-7", kind: "note", body: "Use **bold** text", mentions: ["role:coordinator"], created_at: AT },
    { id: 2, phase: null, author_kind: "coordinator", author_job_id: null, kind: "prompt", body: "Plan text", mentions: [], created_at: AT },
  ],
  jobs: [
    {
      id: "job-7",
      phase: 1,
      agent: "worker",
      state: "succeeded",
      failure_kind: null,
      created_at: AT,
      started_at: AT,
      finished_at: "2026-12-19T10:20:00Z",
      updated_at: "2026-12-19T10:20:00Z",
      target: "codex",
      model: "gpt-5",
      title: "swarm · Phase 1: Store",
      backend_session_id: "7b1e0d44-5c3a-4f1e-9d2b-0123456789ab",
    },
    {
      id: "job-9",
      phase: 2,
      agent: "worker",
      state: "running",
      failure_kind: null,
      created_at: "2026-12-19T10:25:00Z",
      started_at: "2026-12-19T10:30:00Z",
      finished_at: null,
      updated_at: "2026-12-19T10:30:00Z",
      target: null,
      model: null,
      backend_session_id: null,
    },
  ],
  next_after: 2,
};

const screenWidth = (wide: boolean) => vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));

function renderView(overrides: Partial<BoardsViewProps> = {}) {
  // The selected phase reads its journal; a test that needs the answer serves one first.
  if (!vi.isMockFunction(globalThis.fetch)) vi.stubGlobal("fetch", vi.fn().mockReturnValue(new Promise(() => {})));
  const props: BoardsViewProps = { detail: null, diff: null, onDiff: vi.fn(), onNavigate: vi.fn(), ...overrides };
  render(<BoardsView {...props} />, { wrapper: createQueryWrapper() });
  return props;
}

const journal = (overrides: Partial<PhaseJournal["phase"]> = {}): PhaseJournal => ({
  phase: {
    number: 2,
    title: "Tools",
    status: "running",
    summary: "Tools are wired",
    spec_status: "pass",
    quality_status: null,
    base_checkpoint: null,
    impl_checkpoint: null,
    impl_job: "host-1",
    review_job: null,
    files: ["src/tools"],
    depends_on: [1],
    claims: ["src/tools"],
    updated_at: AT,
    ...overrides,
  },
  jobs: [
    {
      id: "host-1",
      agent: "worker",
      state: "succeeded",
      target: "host",
      model: "sonnet",
      started_at: "2026-12-19T10:01:00Z",
      finished_at: "2026-12-19T10:09:00Z",
      tokens: { context_used: null, context_window: null, input: null, output: null, cache_read: null, cache_write: null },
    },
  ],
  posts: [
    {
      id: 5,
      phase: 2,
      kind: "result",
      author_kind: "coordinator",
      author_job_id: "host-1",
      mentions: [],
      created_at: "2026-12-19T10:09:30Z",
      size_bytes: 321,
      first_line: "Implemented the tools",
    },
    {
      id: 6,
      phase: 2,
      kind: "question",
      author_kind: "job",
      author_job_id: "host-1",
      mentions: ["role:coordinator"],
      created_at: "2026-12-19T10:05:00Z",
      size_bytes: 12,
      first_line: "Which path?",
    },
  ],
});

const field = (region: HTMLElement, label: string) => within(region).getByText(label).nextElementSibling;

const serveJournal = (body: unknown, status = 200) => {
  const fetcher = vi.fn().mockResolvedValue({ ok: status < 400, status, json: async () => body });
  vi.stubGlobal("fetch", fetcher);
  return fetcher;
};

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("BoardsView board page", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows one status line and one next action line in place of summary cards", () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-12-19T10:05:00Z"));
    renderView({ detail });
    expect(screen.getByRole("heading", { level: 1, name: "swarm" })).toBeInTheDocument();
    const summary = screen.getByRole("region", { name: "Summary" });
    expect(summary.querySelector("dl")).toBeNull();
    expect(summary.querySelectorAll("p")).toHaveLength(2);
    const [status, next] = Array.from(summary.querySelectorAll("p"));
    for (const text of [
      "active",
      "The plan is in progress. The next action can run.",
      "Phase 2: Tools",
      "1 of 2 phases done",
      "1 done · 1 running",
      "1 running · 0 queued · 1 finished",
      "Revision 4",
    ])
      expect(status).toHaveTextContent(text);
    const updated = within(summary).getByText("5 minutes ago");
    expect(updated).toHaveAttribute("dateTime", AT);
    expect(next).toHaveTextContent("Next action: Review phase 2");
    expect(screen.queryByRole("region", { name: "Agents" })).toBeNull();
    expect(screen.queryByRole("link", { name: "Agents" })).toBeNull();
  });

  it("names the needed action and the blocked phases of a blocked board", () => {
    renderView({
      detail: {
        ...detail,
        board: { ...detail.board, status: "BLOCKED", current_phase: 0, state: { next_action: "Choose a database" }, phases: [phase(1, "Store", "blocked")] },
      },
    });
    const summary = screen.getByRole("region", { name: "Summary" });
    expect(summary).toHaveTextContent("Needed: Choose a database");
    expect(summary).toHaveTextContent("Blocked: Phase 1: Store");
    expect(summary).toHaveTextContent("Waiting on the user.");
    expect(summary).toHaveTextContent("No phase has started.");
  });

  it("selects the current phase and shows its jobs, each title linked to the console", () => {
    const props = renderView({ detail });
    const timeline = screen.getByRole("region", { name: "Phase timeline" });
    expect(within(timeline).getByRole("button", { name: "Phase 2: Tools" })).toHaveAttribute("aria-current", "true");
    const pane = screen.getByRole("region", { name: "Phase 2: Tools" });
    const [job] = within(within(pane).getByRole("list", { name: "Phase jobs" })).getAllByRole("listitem");
    for (const text of ["running", "worker", "Target Unknown", "Model Unknown", "Claims src/tools, tests", "Session Not recorded"]) expect(job).toHaveTextContent(text);
    const link = within(job).getByRole("link", { name: "worker · Phase 2: Tools" });
    expect(link).toHaveAttribute("href", "/dashboard/jobs/job-9");
    fireEvent.click(link);
    expect(props.onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-9");

    // One selection drives the list and the pane.
    fireEvent.click(screen.getByRole("button", { name: /Completed phases \(1\)/ }));
    fireEvent.click(within(timeline).getByRole("button", { name: "Phase 1: Store" }));
    const done = screen.getByRole("region", { name: "Phase 1: Store" });
    expect(screen.queryByRole("region", { name: "Phase 2: Tools" })).toBeNull();
    expect(done).toHaveTextContent("src/store.py");
    expect(done).toHaveTextContent("Accepted");
    const finished = within(done).getByRole("list", { name: "Phase jobs" });
    expect(within(finished).getByRole("link", { name: "swarm · Phase 1: Store" })).toHaveAttribute("href", "/dashboard/jobs/job-7");
    expect(finished).toHaveTextContent("Model gpt-5");
    expect(finished).toHaveTextContent("Finished");
    expect(finished).toHaveTextContent("7b1e0d44-5c3a-4f1e-9d2b-0123456789ab");
    expect(within(finished).getByRole("button", { name: "Copy session ID 7b1e0d44…" })).toBeInTheDocument();
  });

  it("lists jobs without a phase in one group", () => {
    const [first] = detail.jobs ?? [];
    renderView({ detail: { ...detail, jobs: [{ ...first, id: "job-0", phase: null, title: "Plan advice", failure_kind: "timeout" }] } });
    const group = screen.getByRole("list", { name: "Jobs without a phase" });
    expect(within(group).getByRole("link", { name: "Plan advice" })).toHaveAttribute("href", "/dashboard/jobs/job-0");
    expect(group).toHaveTextContent("Failure timeout");
  });

  it("says that no job is running for an implementing phase without an active job", () => {
    const stalled = { ...detail, board: { ...detail.board, phases: [phase(1, "Store", "done"), phase(2, "Tools", "implementing")] }, jobs: [] };
    renderView({ detail: stalled });
    expect(screen.getByRole("region", { name: "Phase 2: Tools" })).toHaveTextContent("No job is running for this phase");
    expect(screen.getByRole("region", { name: "Summary" })).toHaveTextContent("No job is running for this phase");
    expect(screen.queryByText("The implement job is running", { exact: false })).toBeNull();
  });

  it("says when the server does not list board jobs, and claims nothing about running jobs", () => {
    const { jobs: _jobs, ...older } = detail;
    renderView({ detail: { ...older, board: { ...detail.board, phases: [phase(2, "Tools", "implementing")] } } });
    expect(screen.getByText(/This server does not list board jobs/)).toBeInTheDocument();
    expect(screen.queryByText("No job is running for this phase", { exact: false })).toBeNull();
    expect(screen.getByRole("list", { name: "Post timeline" })).toHaveTextContent("job job-7");
  });

  it("omits the Session value when an older server sends no session", () => {
    renderView({ detail: { ...detail, jobs: detail.jobs?.map(({ backend_session_id: _session, title: _title, ...job }) => job) } });
    expect(screen.getByRole("list", { name: "Phase jobs" })).not.toHaveTextContent("Session");
  });

  it("shows the latest Coordinator post in Activity and opens it in the detail panel", () => {
    renderView({ detail });
    const activity = screen.getByRole("region", { name: "Activity" });
    const coordinator = within(activity).getByRole("region", { name: "Coordinator" });
    expect(coordinator).toHaveTextContent("Latest post: prompt · Plan text");
    fireEvent.click(within(activity).getByRole("radio", { name: "Oldest first" }));
    const panel = screen.getByRole("region", { name: "Selected post" });
    expect(within(panel).getByRole("article", { name: "note from worker · swarm · Phase 1: Store" })).toBeInTheDocument();
    fireEvent.click(within(coordinator).getByRole("button", { name: "Show post 2" }));
    expect(within(panel).getByRole("article", { name: "prompt from Coordinator" })).toBeInTheDocument();
  });

  it("marks the current phase, lists its steps, and folds done phases into one group", () => {
    renderView({
      detail: {
        ...detail,
        board: {
          ...detail.board,
          phases: [phase(1, "Store", "done"), phase(2, "Tools", "implementing"), phase(3, "Docs", "todo")],
          state: { next_action: "Review phase 2", checklist: [{ phase: 2, step: "Run spec review", status: "doing" }] },
        },
      },
    });
    const timeline = screen.getByRole("region", { name: "Phase timeline" });
    expect(timeline).toHaveTextContent("Current");
    expect(within(timeline).getByRole("button", { name: "Phase 3: Docs" })).not.toHaveAttribute("aria-current");
    const pane = screen.getByRole("region", { name: "Phase 2: Tools" });
    expect(pane).toHaveTextContent("src/tools, tests");
    expect(within(pane).getByRole("list", { name: "Phase steps" })).toHaveTextContent("Run spec review");
    expect(pane).toHaveTextContent("Steps: 0 of 1 done");

    expect(within(timeline).queryByRole("button", { name: "Phase 1: Store" })).toBeNull();
    const group = within(timeline).getByRole("button", { name: /Completed phases \(1\)/ });
    expect(group).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(group);
    expect(within(timeline).getByRole("button", { name: "Phase 1: Store" })).toBeInTheDocument();
  });

  it("filters the activity feed by phase, author, and kind, and shows the full post as Markdown", () => {
    renderView({ detail });
    const activity = screen.getByRole("region", { name: "Activity" });
    const feed = within(activity).getByRole("list", { name: "Post timeline" });
    expect(within(feed).getAllByRole("listitem")).toHaveLength(2);
    expect(within(feed).getAllByRole("listitem")[0]).toHaveTextContent("Post 2 · Whole board");
    expect(within(activity).getByRole("status")).toHaveTextContent("Showing 2 of 2 posts");

    fireEvent.change(within(activity).getByLabelText("Author"), { target: { value: "job:job-7" } });
    expect(within(feed).getAllByRole("listitem")).toHaveLength(1);
    expect(within(activity).getByRole("status")).toHaveTextContent("Showing 1 of 2 posts");
    expect(within(activity).getByLabelText("Author")).toHaveDisplayValue("worker · swarm · Phase 1: Store");
    const note = within(activity).getByRole("article", { name: "note from worker · swarm · Phase 1: Store" });
    expect(within(note).getByText("bold").tagName).toBe("STRONG");
    expect(within(note).getByText("To role:coordinator")).toBeInTheDocument();
    expect(field(note, "Phase")).toHaveTextContent("Phase 1: Store");

    fireEvent.change(within(activity).getByLabelText("Kind"), { target: { value: "prompt" } });
    expect(within(activity).getByText("No posts match these filters.")).toBeInTheDocument();
    fireEvent.click(within(activity).getByRole("button", { name: "Clear filters" }));
    fireEvent.change(within(activity).getByLabelText("Phase"), { target: { value: "board" } });
    fireEvent.click(within(within(activity).getByRole("list", { name: "Post timeline" })).getByRole("button", { name: /Plan text/ }));
    const prompt = within(activity).getByRole("article", { name: "prompt from Coordinator" });
    expect(prompt).toHaveTextContent("Whole board");
    expect(field(prompt, "Mentions")).toHaveTextContent("None");
  });

  it("names the worker of a post by a board job, with its job and session IDs and a link to the console", () => {
    const props = renderView({ detail });
    const activity = screen.getByRole("region", { name: "Activity" });
    const feed = within(activity).getByRole("list", { name: "Post timeline" });
    const row = within(feed).getByRole("button", { name: /Use \*\*bold\*\* text/ });
    expect(within(row).getByText("worker · swarm · Phase 1: Store")).toHaveClass("font-semibold");
    expect(row).toHaveTextContent("Post 1 · Phase 1 · ");
    expect(row).toHaveTextContent("· Job job-7 · Session 7b1e0d44");
    expect(within(row).getByText("Job job-7")).toHaveAttribute("title", "job-7");
    expect(within(row).getByText("Session 7b1e0d44")).toHaveAttribute("title", "7b1e0d44-5c3a-4f1e-9d2b-0123456789ab");
    expect(within(feed).getByRole("button", { name: /Plan text/ })).not.toHaveTextContent("Job ");

    fireEvent.click(row);
    const note = within(activity).getByRole("article", { name: "note from worker · swarm · Phase 1: Store" });
    expect(field(note, "Agent")).toHaveTextContent("worker");
    expect(field(note, "Job title")).toHaveTextContent("swarm · Phase 1: Store");
    expect(field(note, "Session")).toHaveTextContent("7b1e0d44-5c3a-4f1e-9d2b-0123456789ab");
    expect(within(note).getByRole("button", { name: "Copy session ID 7b1e0d44…" })).toBeInTheDocument();
    expect(field(note, "Target")).toHaveTextContent("codex");
    expect(field(note, "Model")).toHaveTextContent("gpt-5");
    const link = within(note).getByRole("link", { name: "Open job job-7 in the console" });
    expect(link).toHaveAttribute("href", "/dashboard/jobs/job-7");
    fireEvent.click(link);
    expect(props.onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-7");
  });

  it("goes to the selected post from the list only while the post is below the list", () => {
    const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
    for (const wide of [true, false]) {
      screenWidth(wide);
      renderView({ detail });
      scroll.mockClear();
      fireEvent.click(within(screen.getByRole("list", { name: "Post timeline" })).getByRole("button", { name: /Use \*\*bold\*\* text/ }));
      const panel = screen.getByRole("region", { name: "Selected post" });
      expect(within(panel).getByRole("article", { name: /^note from worker/ })).toBeInTheDocument();
      expect(scroll).toHaveBeenCalledTimes(wide ? 0 : 1);
      if (wide) expect(panel).not.toHaveFocus();
      else expect(panel).toHaveFocus();
      cleanup();
    }
  });

  it("omits the session part for a job without a session and keeps the job ID for a job outside the board", () => {
    const posts = [
      { id: 3, phase: 2, author_kind: "job", author_job_id: "job-9", kind: "question", body: "Which path?", mentions: [], created_at: AT },
      { id: 4, phase: 2, author_kind: "job", author_job_id: "job-x", kind: "note", body: "Elsewhere", mentions: [], created_at: AT },
    ];
    renderView({ detail: { ...detail, posts } });
    const activity = screen.getByRole("region", { name: "Activity" });
    const feed = within(activity).getByRole("list", { name: "Post timeline" });
    const known = within(feed).getByRole("button", { name: /Which path\?/ });
    expect(known).toHaveTextContent("worker · Phase 2: Tools");
    expect(known).toHaveTextContent("· Job job-9");
    expect(known).not.toHaveTextContent("Session");
    const outside = within(feed).getByRole("button", { name: /Elsewhere/ });
    expect(outside).toHaveTextContent("job job-x");
    expect(outside).not.toHaveTextContent("Job job-x");
    const authors = Array.from((within(activity).getByLabelText("Author") as HTMLSelectElement).options).map((option) => option.textContent);
    expect(authors).toEqual(["All authors", "job job-x", "worker · Phase 2: Tools"]);

    fireEvent.click(known);
    const question = within(activity).getByRole("article", { name: "question from worker · Phase 2: Tools" });
    expect(field(question, "Job title")).toHaveTextContent("Not recorded");
    expect(field(question, "Session")).toHaveTextContent("Not recorded");
    expect(within(question).queryByText("Target")).toBeNull();
    fireEvent.click(outside);
    const note = within(activity).getByRole("article", { name: "note from job job-x" });
    expect(within(note).queryByText("Agent")).toBeNull();
  });

  it("sorts the activity feed oldest first on request", () => {
    renderView({ detail });
    const activity = screen.getByRole("region", { name: "Activity" });
    const order = within(activity).getByRole("radiogroup", { name: "Post order" });
    expect(within(order).getByRole("radio", { name: "Newest first" })).toBeChecked();
    fireEvent.click(within(order).getByRole("radio", { name: "Oldest first" }));
    const items = within(within(activity).getByRole("list", { name: "Post timeline" })).getAllByRole("listitem");
    expect(items.map((item) => item.textContent)).toEqual([expect.stringContaining("Post 1"), expect.stringContaining("Post 2")]);
  });

  it("links back to the Overview, which lists the boards", () => {
    const props = renderView({ detail: null, detailLoading: true, detailError: "Board failed" });
    expect(screen.getByText("Loading board")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("Board failed");
    const back = screen.getByRole("link", { name: "Overview" });
    expect(back).toHaveAttribute("href", "/dashboard/");
    fireEvent.click(back);
    expect(props.onNavigate).toHaveBeenCalledWith("/dashboard/");
  });

  const PATCH = [
    "--- a/src/a.py",
    "+++ b/src/a.py",
    "@@ -10,3 +10,3 @@ def run():",
    " keep",
    "-old value",
    "+new value that is long enough to wrap",
    " tail",
    "Binary files a/logo.png and b/logo.png differ",
    "",
  ].join("\n");
  const DIFF: BoardDiff = {
    changed: [
      { path: "src/a.py", status: "modified", binary: false },
      { path: "logo.png", status: "added", binary: true },
    ],
    patch: PATCH,
    truncated: false,
  };

  it("asks for a diff of the chosen checkpoints", () => {
    const props = renderView({ detail });
    expect(screen.getByLabelText("Base checkpoint")).toHaveValue("c1");
    expect(screen.getByLabelText("Target checkpoint")).toHaveValue("c2");
    fireEvent.change(screen.getByLabelText("Base checkpoint"), { target: { value: "c2" } });
    fireEvent.click(screen.getByRole("button", { name: "Show diff" }));
    expect(props.onDiff).toHaveBeenCalledWith({ base: "c2", target: "c2" });
    expect(screen.getByRole("list", { name: "Checkpoints" })).toHaveTextContent("1,200 files · 34,567 bytes");
  });

  it("lists changed files with counts and shows each hunk with line numbers and signs", () => {
    renderView({ detail, diff: DIFF });
    const diff = screen.getByRole("region", { name: "Diff" });
    expect(within(diff).queryByRole("alert")).toBeNull();
    expect(diff).toHaveTextContent("2 changed files");
    const files = within(diff).getByRole("navigation", { name: "Changed files" });
    expect(within(files).getAllByRole("listitem")[0]).toHaveTextContent("src/a.pymodified+11 added line-11 removed line");
    expect(within(files).getAllByRole("listitem")[1]).toHaveTextContent("logo.pngaddedBinary+00 added lines-00 removed lines");
    expect(within(files).getAllByText("1 added line")).toHaveLength(1);

    const fileDiffs = within(diff).getByRole("list", { name: "File diffs" });
    const hunk = within(fileDiffs).getByRole("table", { name: /Lines of hunk 1/ });
    const rows = within(hunk).getAllByRole("row").slice(1);
    expect(rows.map((row) => Array.from((row as HTMLTableRowElement).cells).map((cell) => cell.textContent))).toEqual([
      ["10", "10", " Unchanged", "keep"],
      ["11", "", "-Removed", "old value"],
      ["", "11", "+Added", "new value that is long enough to wrap"],
      ["12", "12", " Unchanged", "tail"],
    ]);
    expect(within(fileDiffs).getByText("Binary files a/logo.png and b/logo.png differ")).toBeInTheDocument();

    fireEvent.click(within(fileDiffs).getByRole("button", { name: "Hunk 1: @@ -10,3 +10,3 @@ def run():" }));
    expect(within(fileDiffs).queryByRole("table")).toBeNull();
    fireEvent.click(within(fileDiffs).getByRole("button", { name: "src/a.py" }));
    expect(within(fileDiffs).getByRole("button", { name: "src/a.py" })).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(within(diff).getByRole("button", { name: "Expand all files" }));
    expect(within(fileDiffs).getByRole("button", { name: "src/a.py" })).toHaveAttribute("aria-expanded", "true");

    expect(diff.querySelector("pre")).toBeNull();
    fireEvent.click(within(diff).getByRole("button", { name: "Raw patch" }));
    expect(diff.querySelector("pre")).toHaveTextContent("+++ b/src/a.py");
  });

  it("warns that a truncated patch is cut at 256 KiB and marks the files it cut", () => {
    const cut = PATCH.split("\n").slice(0, 5).join("\n");
    renderView({ detail, diff: { ...DIFF, patch: cut, truncated: true } });
    const diff = screen.getByRole("region", { name: "Diff" });
    const alert = within(diff).getByRole("alert");
    expect(within(alert).getByText("The patch is cut at 256 KiB.")).toBeInTheDocument();
    expect(alert).toHaveTextContent("Later files can be missing or incomplete.");
    const files = within(diff).getByRole("navigation", { name: "Changed files" });
    expect(within(files).getAllByRole("listitem")[0]).toHaveTextContent("Incomplete");
    expect(within(files).getAllByRole("listitem")[1]).toHaveTextContent("Missing");
    expect(within(diff).getByText("This hunk is incomplete: the patch ends before its last line.")).toBeInTheDocument();
    expect(within(diff).getByText("Not in the patch: the patch was cut before this file.")).toBeInTheDocument();
  });

  it("says when a diff has no changed files", () => {
    renderView({ detail, diff: { changed: [], patch: "", truncated: false } });
    expect(within(screen.getByRole("region", { name: "Diff" })).getByText("No changed files.")).toBeInTheDocument();
  });

  it("shows the journal of the selected phase from the server", async () => {
    screenWidth(true);
    const fetcher = serveJournal(journal());
    renderView({ detail });
    const region = await screen.findByRole("region", { name: "Phase 2 journal" });
    await within(region).findByText("Tools are wired");
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/boards/b1/phases/2/journal", expect.objectContaining({ cache: "no-store" }));
    expect(field(region, "Status")).toHaveTextContent("running");
    expect(field(region, "Spec status")).toHaveTextContent("pass");
    expect(field(region, "Quality status")).toHaveTextContent("Not set");
    // The pane already lists the board jobs of the phase.
    expect(within(region).queryByRole("table", { name: "Phase jobs" })).toBeNull();

    const posts = within(region).getByRole("list", { name: "Phase posts" });
    expect(within(posts).getAllByRole("listitem")).toHaveLength(2);
    expect(within(posts).getAllByRole("listitem")[0]).toHaveTextContent("Post 5 · result from job host-1 · 2026-12-19T10:09:30Z · 321 bytes");
    expect(within(posts).getAllByRole("listitem")[0]).toHaveTextContent("Implemented the tools");
    expect(within(posts).getAllByRole("listitem")[1]).toHaveTextContent("To role:coordinator");
  });

  it("lists the journal jobs when the server sends no board job list", async () => {
    screenWidth(true);
    serveJournal(journal());
    const { jobs: _jobs, ...older } = detail;
    renderView({ detail: older });
    const jobs = await screen.findByRole("table", { name: "Phase jobs" });
    expect(within(jobs).getByRole("row", { name: /host-1 worker succeeded sonnet 2026-12-19T10:01:00Z 2026-12-19T10:09:00Z/ })).toBeInTheDocument();
  });

  it("shows Not set for each null status and never renders PENDING", async () => {
    screenWidth(true);
    serveJournal({ ...journal({ summary: null, spec_status: null, quality_status: null }), jobs: [], posts: [] });
    const { jobs: _jobs, ...older } = detail;
    renderView({ detail: older });
    const region = await screen.findByRole("region", { name: "Phase 2 journal" });
    await within(region).findByText("No posts yet.");
    for (const label of ["Summary", "Spec status", "Quality status"]) expect(field(region, label)).toHaveTextContent("Not set");
    expect(within(region).getByText("No jobs yet.")).toBeInTheDocument();
    expect(within(region).getByText("No posts yet.")).toBeInTheDocument();
    expect(screen.queryByText(/pending/i)).toBeNull();
  });

  it("lists the jobs instead of a table on a narrow screen", async () => {
    screenWidth(false);
    serveJournal(journal());
    const { jobs: _jobs, ...older } = detail;
    renderView({ detail: older });
    const region = await screen.findByRole("region", { name: "Phase 2 journal" });
    const jobs = await within(region).findByRole("list", { name: "Phase jobs" });
    expect(within(region).queryByRole("table")).toBeNull();
    expect(jobs).toHaveTextContent("host-1 · worker · succeeded");
    expect(jobs).toHaveTextContent("Model sonnet");
  });

  it("switches to another phase and shows a journal error", async () => {
    screenWidth(true);
    const fetcher = serveJournal({ error: "Phase does not exist on this board.", code: "not_found" }, 404);
    renderView({ detail });
    fireEvent.click(screen.getByRole("button", { name: /Completed phases \(1\)/ }));
    fireEvent.click(screen.getByRole("button", { name: "Phase 1: Store" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Phase does not exist on this board."));
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/boards/b1/phases/1/journal", expect.anything());
  });

  it("disables the diff until the board has two checkpoints", () => {
    renderView({ detail: { ...detail, checkpoints: [checkpoint("c1", "base", null)] } });
    expect(screen.getByRole("button", { name: "Show diff" })).toBeDisabled();
  });
});
