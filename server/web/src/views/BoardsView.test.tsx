import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { BoardCheckpoint, BoardDetail, BoardPhase, BoardSummary } from "../api";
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
  checkpoints: [checkpoint("c1", "base", null), checkpoint("c2", "impl", 1)],
  posts: [
    { id: 1, phase: 1, author_kind: "job", author_job_id: "job-7", kind: "note", body: "Use **bold** text", mentions: ["role:coordinator"], created_at: AT },
    { id: 2, phase: null, author_kind: "coordinator", author_job_id: null, kind: "prompt", body: "Plan text", mentions: [], created_at: AT },
  ],
  next_after: 2,
};

const screenWidth = (wide: boolean) => vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));

function renderView(overrides: Partial<BoardsViewProps> = {}) {
  const props: BoardsViewProps = { detail: null, diff: null, onDiff: vi.fn(), onNavigate: vi.fn(), ...overrides };
  render(<BoardsView {...props} />);
  return props;
}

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

  it("disables the diff until the board has two checkpoints", () => {
    renderView({ detail: { ...detail, checkpoints: [checkpoint("c1", "base", null)] } });
    expect(screen.getByRole("button", { name: "Show diff" })).toBeDisabled();
  });
});
