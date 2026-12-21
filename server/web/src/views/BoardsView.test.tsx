import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { BoardCheckpoint, BoardDetail, BoardPhase, BoardSummary, PhaseJournal } from "../api";
import { createQueryWrapper } from "../test/query";
import { BoardList, BoardsView, type BoardsViewProps } from "./BoardsView";

const AT = "2026-12-19T10:00:00Z";

const boards: BoardSummary[] = [
  { id: "b2", project: "/work/web", slug: "redesign", status: "active", current_phase: 2, updated_at: AT },
  { id: "b1", project: "/work/api", slug: "swarm", status: "done", current_phase: null, updated_at: AT },
];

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
  next_after: 2,
};

const screenWidth = (wide: boolean) => vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));

function renderView(overrides: Partial<BoardsViewProps> = {}) {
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

describe("BoardList", () => {
  const renderList = (overrides: Partial<Parameters<typeof BoardList>[0]> = {}) => {
    const props = { boards, headingLevel: 2 as const, onNavigate: vi.fn(), ...overrides };
    render(<BoardList {...props} />);
    return props;
  };

  it("groups boards by project under an h2 Boards heading and opens a board inside the app", () => {
    const props = renderList();
    expect(screen.getByRole("heading", { level: 2, name: "Boards" })).toBeInTheDocument();
    expect(screen.getAllByRole("heading", { level: 3 }).map((h) => h.textContent)).toEqual(["/work/api", "/work/web"]);
    expect(screen.getByRole("region", { name: "Boards" })).toBeInTheDocument();
    expect(screen.getByText("active · Phase 2")).toBeInTheDocument();
    const link = screen.getByRole("link", { name: "swarm" });
    expect(link).toHaveAttribute("href", "/dashboard/boards/b1");
    fireEvent.click(link);
    expect(props.onNavigate).toHaveBeenCalledWith("/dashboard/boards/b1");
  });

  it("uses an h1 Boards heading and h2 project headings at level 1", () => {
    renderList({ headingLevel: 1 });
    expect(screen.getByRole("heading", { level: 1, name: "Boards" })).toBeInTheDocument();
    expect(screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent)).toEqual(["/work/api", "/work/web"]);
  });

  it("shows an empty message and an error", () => {
    renderList({ boards: [], error: "Boards failed" });
    expect(screen.getByText("No boards yet. A plan run creates one.")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("Boards failed");
  });

  it("shows a loading message before the first list arrives", () => {
    renderList({ boards: null, loading: true });
    expect(screen.getByText("Loading boards")).toBeInTheDocument();
  });
});

describe("BoardsView board page", () => {
  it("shows the state, the phase table with claims, and posts rendered as Markdown", () => {
    screenWidth(true);
    renderView({ detail });
    expect(screen.getByRole("heading", { level: 1, name: "swarm" })).toBeInTheDocument();
    expect(screen.getByText("Review phase 2")).toBeInTheDocument();
    const table = screen.getByRole("table", { name: "Phases" });
    expect(within(table).getByRole("row", { name: /2 Tools running src\/tools, tests/ })).toBeInTheDocument();
    const timeline = screen.getByRole("list", { name: "Post timeline" });
    expect(within(timeline).getAllByRole("article")).toHaveLength(2);
    const note = screen.getByRole("article", { name: "note from job job-7" });
    expect(within(note).getByText("bold").tagName).toBe("STRONG");
    expect(within(note).getByText("To role:coordinator")).toBeInTheDocument();
    expect(screen.getByRole("article", { name: "prompt from coordinator" })).toHaveTextContent("Whole board");
  });

  it("lists phases instead of a table on a narrow screen", () => {
    screenWidth(false);
    renderView({ detail });
    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.getByText("Phase 2: Tools")).toBeInTheDocument();
    expect(screen.getByText("Claims: src/tools, tests")).toBeInTheDocument();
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

  it("asks for a diff of the chosen checkpoints and shows the changed files and patch", () => {
    const props = renderView({
      detail,
      diff: {
        changed: [
          { path: "src/a.py", status: "modified", binary: false },
          { path: "logo.png", status: "added", binary: true },
        ],
        patch: "--- a/src/a.py\n+++ b/src/a.py",
        truncated: true,
      },
    });
    expect(screen.getByLabelText("Base checkpoint")).toHaveValue("c1");
    expect(screen.getByLabelText("Target checkpoint")).toHaveValue("c2");
    fireEvent.change(screen.getByLabelText("Base checkpoint"), { target: { value: "c2" } });
    fireEvent.click(screen.getByRole("button", { name: "Show diff" }));
    expect(props.onDiff).toHaveBeenCalledWith({ base: "c2", target: "c2" });
    const diff = screen.getByRole("region", { name: "Diff" });
    expect(within(diff).getByText("modified src/a.py")).toBeInTheDocument();
    expect(within(diff).getByText("added logo.png (binary)")).toBeInTheDocument();
    expect(within(diff).getByText("The patch is cut at 256 KiB.")).toBeInTheDocument();
    expect(diff.querySelector("pre")).toHaveTextContent("+++ b/src/a.py");
  });

  it("loads nothing until a phase is chosen, then shows its journal from the server", async () => {
    screenWidth(true);
    const fetcher = serveJournal(journal());
    renderView({ detail });
    expect(screen.queryByRole("region", { name: "Phase 2 journal" })).toBeNull();
    expect(fetcher).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Journal for phase 2" }));
    const region = await screen.findByRole("region", { name: "Phase 2 journal" });
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/boards/b1/phases/2/journal", expect.objectContaining({ cache: "no-store" }));
    expect(screen.getByRole("button", { name: "Journal for phase 2" })).toHaveAttribute("aria-pressed", "true");
    expect(field(region, "Status")).toHaveTextContent("running");
    expect(field(region, "Summary")).toHaveTextContent("Tools are wired");
    expect(field(region, "Spec status")).toHaveTextContent("pass");
    expect(field(region, "Quality status")).toHaveTextContent("Not set");

    const jobs = within(region).getByRole("table", { name: "Phase jobs" });
    expect(within(jobs).getByRole("row", { name: /host-1 worker succeeded sonnet 2026-12-19T10:01:00Z 2026-12-19T10:09:00Z/ })).toBeInTheDocument();

    const posts = within(region).getByRole("list", { name: "Phase posts" });
    expect(within(posts).getAllByRole("listitem")).toHaveLength(2);
    expect(within(posts).getAllByRole("listitem")[0]).toHaveTextContent("Post 5 · result from job host-1 · 2026-12-19T10:09:30Z · 321 bytes");
    expect(within(posts).getAllByRole("listitem")[0]).toHaveTextContent("Implemented the tools");
    expect(within(posts).getAllByRole("listitem")[1]).toHaveTextContent("To role:coordinator");
  });

  it("shows Not set for each null status and never renders PENDING", async () => {
    screenWidth(true);
    serveJournal({ ...journal({ summary: null, spec_status: null, quality_status: null }), jobs: [], posts: [] });
    renderView({ detail });
    fireEvent.click(screen.getByRole("button", { name: "Journal for phase 2" }));
    const region = await screen.findByRole("region", { name: "Phase 2 journal" });
    for (const label of ["Summary", "Spec status", "Quality status"]) expect(field(region, label)).toHaveTextContent("Not set");
    expect(within(region).getByText("No jobs yet.")).toBeInTheDocument();
    expect(within(region).getByText("No posts yet.")).toBeInTheDocument();
    expect(screen.queryByText(/pending/i)).toBeNull();
  });

  it("lists the jobs instead of a table on a narrow screen", async () => {
    screenWidth(false);
    serveJournal(journal());
    renderView({ detail });
    fireEvent.click(screen.getByRole("button", { name: "Journal for phase 2" }));
    const region = await screen.findByRole("region", { name: "Phase 2 journal" });
    expect(within(region).queryByRole("table")).toBeNull();
    const jobs = within(region).getByRole("list", { name: "Phase jobs" });
    expect(jobs).toHaveTextContent("host-1 · worker · succeeded");
    expect(jobs).toHaveTextContent("Model sonnet");
  });

  it("switches to another phase and shows a journal error", async () => {
    screenWidth(true);
    const fetcher = serveJournal({ error: "Phase does not exist on this board.", code: "not_found" }, 404);
    renderView({ detail });
    fireEvent.click(screen.getByRole("button", { name: "Journal for phase 1" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Phase does not exist on this board."));
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/boards/b1/phases/1/journal", expect.anything());
  });

  it("disables the diff until the board has two checkpoints", () => {
    renderView({ detail: { ...detail, checkpoints: [checkpoint("c1", "base", null)] } });
    expect(screen.getByRole("button", { name: "Show diff" })).toBeDisabled();
  });
});
