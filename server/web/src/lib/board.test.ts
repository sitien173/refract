import { describe, expect, it } from "vitest";
import type { BoardJob, BoardPhase, BoardPost, BoardSummary } from "../api";
import {
  authorLabel,
  type Board,
  blockersOf,
  boardJobHeading,
  boardLinkForJob,
  boardStatusInfo,
  checklistOf,
  currentPhaseOf,
  defaultPhaseOf,
  doneBoardsByRepo,
  filterPosts,
  formatAgo,
  hasBlockers,
  indexBoardJobs,
  isActivePhase,
  latestCoordinatorPost,
  nextActionOf,
  openBoards,
  PHASE_STATUSES,
  phaseProgress,
  phaseStatusInfo,
  phaseStatusText,
  postFilterOptions,
  postJob,
  postKindTone,
  postPreview,
  sortBoardJobs,
} from "./board";

const AT = "2026-12-19T10:00:00Z";

const phase = (number: number, status: string, title = `Phase title ${number}`): BoardPhase => ({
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

const board = (overrides: Partial<Board> = {}): Board => ({
  id: "b1",
  project: "/work",
  slug: "plan",
  status: "ACTIVE",
  current_phase: 2,
  updated_at: AT,
  revision: 3,
  state: {},
  phases: [phase(1, "done"), phase(2, "implementing"), phase(3, "todo")],
  claims: {},
  created_at: AT,
  ...overrides,
});

const job = (id: string, state: string, updated_at: string): BoardJob => ({
  id,
  phase: 1,
  agent: "worker",
  state,
  failure_kind: null,
  created_at: AT,
  started_at: null,
  finished_at: null,
  updated_at,
  target: null,
  model: null,
});

const post = (id: number, overrides: Partial<BoardPost> = {}): BoardPost => ({
  id,
  phase: null,
  author_kind: "coordinator",
  author_job_id: null,
  kind: "note",
  body: `Body ${id}`,
  mentions: [],
  created_at: AT,
  ...overrides,
});

describe("board status and phases", () => {
  it("explains each documented board status and marks an unknown one", () => {
    expect(boardStatusInfo("BLOCKED")).toMatchObject({ label: "BLOCKED", tone: "destructive" });
    expect(boardStatusInfo("BLOCKED").meaning).toContain("Waiting on the user");
    expect(boardStatusInfo("done").meaning).toBe("The plan finished and passed final verification.");
    expect(boardStatusInfo("PAUSED")).toMatchObject({ label: "PAUSED", tone: "muted" });
    expect(boardStatusInfo("").label).toBe("Unknown");
  });

  it("reads current phase 0 or null as none, and takes a missing row's title from the summary", () => {
    expect(currentPhaseOf(board({ current_phase: 0 }))).toBeNull();
    expect(currentPhaseOf(board({ current_phase: null }))).toBeNull();
    expect(currentPhaseOf(board())).toMatchObject({ number: 2, title: "Phase title 2" });
    expect(currentPhaseOf(board({ current_phase: 9, current_phase_title: "Later" }))).toEqual({ number: 9, title: "Later", phase: null });
    expect(currentPhaseOf(board({ current_phase: 9 }))?.title).toBeNull();
  });

  it("counts phases by status in workflow order with unknown statuses last", () => {
    const progress = phaseProgress([phase(1, "todo"), phase(2, "done"), phase(3, "weird"), phase(4, "done"), phase(5, "blocked")]);
    expect(progress).toEqual({
      done: 2,
      total: 5,
      counts: [
        { status: "todo", count: 1 },
        { status: "done", count: 2 },
        { status: "blocked", count: 1 },
        { status: "weird", count: 1 },
      ],
    });
  });

  it("describes each phase status of a board and no other", () => {
    expect(PHASE_STATUSES).toEqual(["todo", "implementing", "implemented", "reviewing", "done", "blocked", "requeued"]);
    expect(phaseStatusInfo("done")).toEqual({ meaning: "Accepted", tone: "success" });
    expect(phaseStatusInfo("requeued")).toEqual({ meaning: "Queued to run again", tone: "warning" });
    expect(phaseStatusInfo("weird")).toEqual({ meaning: null, tone: "muted" });
    for (const status of PHASE_STATUSES) expect(phaseStatusInfo(status).meaning).not.toBeNull();
  });

  it("counts started phases as active and leaves todo, done, and blocked phases out", () => {
    for (const status of ["implementing", "implemented", "reviewing", "requeued"]) expect(isActivePhase(phase(1, status))).toBe(true);
    for (const status of ["todo", "done", "blocked"]) expect(isActivePhase(phase(1, status))).toBe(false);
  });

  it("reports blockers only from a BLOCKED status or blocked phases", () => {
    const clear = blockersOf(board({ state: { next_action: "Execute Phase 2" } }));
    expect(clear).toEqual({ boardBlocked: false, needed: null, phases: [] });
    expect(hasBlockers(clear)).toBe(false);
    const blocked = blockersOf(board({ status: "BLOCKED", state: { next_action: "Choose a database" }, phases: [phase(1, "blocked")] }));
    expect(blocked.needed).toBe("Choose a database");
    expect(blocked.phases.map((item) => item.number)).toEqual([1]);
    expect(blockersOf(board({ status: "BLOCKED" })).needed).toBeNull();
    expect(nextActionOf(board({ state: { next_action: "  " } }))).toBeNull();
  });

  it("reads checklist steps and skips malformed entries", () => {
    const steps = checklistOf(board({ state: { checklist: [{ phase: 2, step: "Run spec review", status: "doing" }, { step: "" }, "bad", { step: "Checkpoint" }] } }));
    expect(steps).toEqual([
      { phase: 2, step: "Run spec review", status: "doing" },
      { phase: null, step: "Checkpoint", status: "Unknown" },
    ]);
    expect(checklistOf(board({ state: { checklist: "none" } }))).toEqual([]);
  });

  it("selects the current phase, else the first phase that is not done, else the last phase", () => {
    const phases = [phase(3, "todo"), phase(1, "done"), phase(2, "todo")];
    expect(defaultPhaseOf(board({ current_phase: 3, phases }))).toBe(3);
    expect(defaultPhaseOf(board({ current_phase: 0, phases }))).toBe(2);
    expect(defaultPhaseOf(board({ current_phase: 9, phases: [phase(2, "done"), phase(1, "done")] }))).toBe(2);
    expect(defaultPhaseOf(board({ phases: [] }))).toBeNull();
  });

  it("says that no job is running for an implementing phase only when the board has no active job", () => {
    expect(phaseStatusText("implementing", { running: 0, queued: 0 })).toBe("No job is running for this phase");
    expect(phaseStatusText("implementing", { running: 1, queued: 0 })).toBe("The implement job is running");
    expect(phaseStatusText("implementing", { running: 0, queued: 1 })).toBe("The implement job is running");
    expect(phaseStatusText("done", { running: 0, queued: 0 })).toBe("Accepted");
    expect(phaseStatusText("weird", { running: 0, queued: 0 })).toBe("");
  });

  it("links a job to a board only on one slug and repository match", () => {
    const summary = (id: string, project: string, slug = "swarm") => ({ id, project, slug, status: "active", current_phase: 1, updated_at: AT });
    const jobOf = (session: string | null, project_root: string | null, repo_root?: string) => ({ session, project_root, repo_root }) as Parameters<typeof boardLinkForJob>[0];
    const boards = [summary("b1", "C:/work/api"), summary("b2", "/work/web")];
    expect(boardLinkForJob(jobOf("swarm", "C:\\work\\api\\"), boards)).toBe("/dashboard/boards/b1");
    expect(boardLinkForJob(jobOf("swarm:phase:2", "/elsewhere/wt", "C:/work/api"), boards)).toBe("/dashboard/boards/b1");
    expect(boardLinkForJob(jobOf("other", "C:/work/api"), boards)).toBeNull();
    expect(boardLinkForJob(jobOf("swarm", "/elsewhere"), boards)).toBeNull();
    expect(boardLinkForJob(jobOf(null, "C:/work/api"), boards)).toBeNull();
    expect(boardLinkForJob(jobOf("swarm", "/work/wt", "/work/web"), [summary("a", "/work/wt"), summary("b", "/work/web")])).toBeNull();
  });
});

describe("board jobs and posts", () => {
  it("sorts jobs in plan order: by phase with unphased jobs last, then oldest first, then by ID", () => {
    const at = (phaseNumber: number | null, created_at: string, id: string, state = "succeeded"): BoardJob => ({ ...job(id, state, created_at), phase: phaseNumber, created_at });
    const sorted = sortBoardJobs([
      at(null, "2026-12-19T08:00:00Z", "loose"),
      at(6, "2026-12-19T12:00:00Z", "p6-review", "running"),
      at(1, "2026-12-19T10:00:00Z", "p1-review"),
      at(6, "2026-12-19T11:00:00Z", "p6-impl"),
      at(1, "2026-12-19T09:00:00Z", "p1-impl"),
      at(2, "2026-12-19T10:30:00Z", "p2-b", "queued"),
      at(2, "2026-12-19T10:30:00Z", "p2-a"),
    ]);
    expect(sorted.map((item) => item.id)).toEqual(["p1-impl", "p1-review", "p2-a", "p2-b", "p6-impl", "p6-review", "loose"]);
  });

  it("filters posts by phase, author, and kind, and sorts them either way", () => {
    const posts = [post(1, { phase: 1, author_kind: "job", author_job_id: "j1", kind: "note" }), post(2), post(3, { phase: 1, kind: "decision" })];
    const all = { phase: "all", author: "all", kind: "all" };
    expect(filterPosts(posts, all, "newest").map((item) => item.id)).toEqual([3, 2, 1]);
    expect(filterPosts(posts, all, "oldest").map((item) => item.id)).toEqual([1, 2, 3]);
    expect(filterPosts(posts, { ...all, phase: "board" }, "newest").map((item) => item.id)).toEqual([2]);
    expect(filterPosts(posts, { ...all, phase: "1" }, "oldest").map((item) => item.id)).toEqual([1, 3]);
    expect(filterPosts(posts, { ...all, author: "job:j1" }, "newest").map((item) => item.id)).toEqual([1]);
    expect(filterPosts(posts, { ...all, kind: "decision" }, "newest").map((item) => item.id)).toEqual([3]);
    expect(postFilterOptions(posts)).toEqual({
      phases: [1],
      hasBoardPosts: true,
      authors: [
        { key: "coordinator", label: "Coordinator" },
        { key: "job:j1", label: "job j1" },
      ],
      kinds: ["decision", "note"],
    });
  });

  it("tones the post kinds, and a kind with no entry reads as muted", () => {
    expect(postKindTone("decision")).toBe("primary");
    expect(postKindTone("question")).toBe("warning");
    expect(postKindTone("result")).toBe("success");
    expect(postKindTone("note")).toBe("muted");
    expect(postKindTone("unknown-kind")).toBe("muted");
  });

  it("labels a post by a board job with the worker agent and job title, and keeps the job ID for other jobs", () => {
    const phases = [phase(1, "done", "Store")];
    const jobs = indexBoardJobs([
      { ...job("j1", "succeeded", AT), title: "swarm · Phase 1: Store" },
      { ...job("j2", "running", AT), agent: "reviewer", title: null },
      { ...job("j3", "running", AT), phase: null, agent: "" },
    ]);
    const by = (id: string) => post(1, { author_kind: "job", author_job_id: id });
    expect(authorLabel(by("j1"), jobs, phases)).toBe("worker · swarm · Phase 1: Store");
    expect(authorLabel(by("j2"), jobs, phases)).toBe("reviewer · Phase 1: Store");
    expect(authorLabel(by("j3"), jobs, phases)).toBe("Unknown · Whole board");
    expect(authorLabel(by("other"), jobs, phases)).toBe("job other");
    expect(authorLabel(by("j1"))).toBe("job j1");
    expect(postJob(by("j2"), jobs)?.agent).toBe("reviewer");
    expect(postJob(by("other"), jobs)).toBeNull();
    expect(postJob(post(1), jobs)).toBeNull();
    expect(postFilterOptions([by("j1"), by("other"), post(2)], jobs, phases).authors).toEqual([
      { key: "coordinator", label: "Coordinator" },
      { key: "job:other", label: "job other" },
      { key: "job:j1", label: "worker · swarm · Phase 1: Store" },
    ]);
  });

  it("heads a job card with its title, or with the agent and phase when it has none", () => {
    const phases = [phase(1, "done", "Store")];
    // The board page already names the board, so a phase job is named by its agent and phase, not its title.
    expect(boardJobHeading({ ...job("j1", "succeeded", AT), title: "swarm · Phase 1: Store" }, phases)).toBe("worker · Phase 1: Store");
    expect(boardJobHeading({ ...job("j1", "succeeded", AT), phase: null, title: "Audit the plan" }, phases)).toBe("worker · Audit the plan");
    expect(boardJobHeading({ ...job("j1", "succeeded", AT), title: "  " }, phases)).toBe("worker · Phase 1: Store");
    expect(boardJobHeading(job("j1", "succeeded", AT), phases)).toBe("worker · Phase 1: Store");
  });

  it("labels authors and previews the first line of a post", () => {
    expect(authorLabel(post(1, { author_kind: "user" }))).toBe("User");
    expect(authorLabel(post(1, { author_kind: "job", author_job_id: "j9" }))).toBe("job j9");
    expect(postPreview("\n## Decision\nMore")).toBe("Decision");
    expect(postPreview("   ")).toBe("Empty post");
    expect(postPreview("x".repeat(200))).toHaveLength(160);
  });

  it("finds the newest Coordinator post", () => {
    expect(latestCoordinatorPost([post(4), post(9), post(12, { author_kind: "job", author_job_id: "j" })])?.id).toBe(9);
    expect(latestCoordinatorPost([])).toBeNull();
  });

  it("formats a relative time and keeps a value that is not a date", () => {
    expect(formatAgo("2026-12-19T10:00:00Z", Date.parse("2026-12-19T10:05:00Z"))).toBe("5 minutes ago");
    expect(formatAgo("soon", 0)).toBe("soon");
  });
});

describe("board list selectors", () => {
  const summary = (id: string, project: string, status: string, updated_at: string): BoardSummary => ({ id, project, slug: id, status, current_phase: null, updated_at });
  const boards = [
    summary("old", "/work/web", "ACTIVE", "2026-12-01T00:00:00Z"),
    summary("done-web", "/work/web", "done", "2026-12-03T00:00:00Z"),
    summary("new", "/work/api", "BLOCKED", "2026-12-05T00:00:00Z"),
    summary("done-api-old", "/work/api", "DONE", "2026-12-02T00:00:00Z"),
    summary("done-api-new", "/work/api", "DONE", "2026-12-04T00:00:00Z"),
  ];

  it("lists the boards that are not done, the latest update first", () => {
    expect(openBoards(boards).map((board) => board.id)).toEqual(["new", "old"]);
  });

  it("groups done boards by repository in name order, the latest update first", () => {
    expect([...doneBoardsByRepo(boards)].map(([repo, items]) => [repo, items.map((board) => board.id)])).toEqual([
      ["/work/api", ["done-api-new", "done-api-old"]],
      ["/work/web", ["done-web"]],
    ]);
  });
});
