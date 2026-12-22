/** Pure helpers for the board page: status meanings, phase progress, blockers, jobs, and post filters. */
import type { BoardDetail, BoardJob, BoardPhase, BoardPost } from "../api";
import { formatRelativeFromServer } from "./overview";

export type Board = BoardDetail["board"];
export type Tone = "success" | "destructive" | "warning" | "primary" | "muted";

export const UNKNOWN = "Unknown";
export const NOT_SET = "Not set";

/** The phase statuses from the board reference, in workflow order. */
export const PHASE_STATUSES = ["todo", "implementing", "waiting", "implemented", "reviewing", "accepted", "done", "blocked", "requeued"] as const;

const BOARD_STATUS: Record<string, { meaning: string; tone: Tone }> = {
  ACTIVE: { meaning: "The plan is in progress. The next action can run.", tone: "primary" },
  BLOCKED: { meaning: "Waiting on the user. The next action names what is needed.", tone: "destructive" },
  DONE: { meaning: "The plan finished and passed final verification.", tone: "success" },
};

const PHASE_STATUS: Record<string, { meaning: string; tone: Tone }> = {
  todo: { meaning: "Not started", tone: "muted" },
  implementing: { meaning: "The implement job is running", tone: "primary" },
  waiting: { meaning: "Waiting for a handoff of a dependency", tone: "warning" },
  implemented: { meaning: "Validation passed; review has not started", tone: "primary" },
  reviewing: { meaning: "The review is running", tone: "primary" },
  accepted: { meaning: "Reviewed; waiting for integration", tone: "primary" },
  done: { meaning: "Accepted", tone: "success" },
  blocked: { meaning: "Blocked", tone: "destructive" },
  requeued: { meaning: "Queued to run again", tone: "warning" },
};

/** Phases in these statuses have started and are not yet done. */
const ACTIVE_PHASE = new Set(["implementing", "waiting", "implemented", "reviewing", "accepted", "requeued"]);

export function boardStatusInfo(status: string): { label: string; meaning: string; tone: Tone } {
  const known = BOARD_STATUS[status.toUpperCase()];
  if (!status) return { label: UNKNOWN, meaning: "The board has no status.", tone: "muted" };
  return known ? { label: status, ...known } : { label: status, meaning: "This dashboard has no description for this status.", tone: "muted" };
}

export function phaseStatusInfo(status: string): { meaning: string | null; tone: Tone } {
  return PHASE_STATUS[status] ?? { meaning: null, tone: "muted" };
}

export const isDonePhase = (phase: BoardPhase) => phase.status === "done";
export const isActivePhase = (phase: BoardPhase) => ACTIVE_PHASE.has(phase.status);

export type CurrentPhase = { number: number; title: string | null; phase: BoardPhase | null };

/** The phase that runs gates now. `current_phase: 0` means no phase has started, so it reads as none. */
export function currentPhaseOf(board: Board): CurrentPhase | null {
  const number = board.current_phase;
  if (number == null || number <= 0) return null;
  const phase = board.phases.find((item) => item.number === number) ?? null;
  return { number, title: phase?.title ?? board.current_phase_title ?? null, phase };
}

export type PhaseProgress = { done: number; total: number; counts: { status: string; count: number }[] };

/** Counts by status in workflow order; a status outside the reference comes last, by name. */
export function phaseProgress(phases: readonly BoardPhase[]): PhaseProgress {
  const counts = new Map<string, number>();
  for (const phase of phases) counts.set(phase.status, (counts.get(phase.status) ?? 0) + 1);
  const rank = (status: string) => {
    const index = (PHASE_STATUSES as readonly string[]).indexOf(status);
    return index === -1 ? PHASE_STATUSES.length : index;
  };
  const ordered = [...counts.entries()].sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b));
  return { done: counts.get("done") ?? 0, total: phases.length, counts: ordered.map(([status, count]) => ({ status, count })) };
}

export function nextActionOf(board: Board): string | null {
  const value = board.state.next_action;
  return typeof value === "string" && value.trim() ? value : null;
}

export type Blockers = { boardBlocked: boolean; needed: string | null; phases: BoardPhase[] };

/** Only what the board records: a BLOCKED status with its next action, and phases with status `blocked`. */
export function blockersOf(board: Board): Blockers {
  const boardBlocked = board.status.toUpperCase() === "BLOCKED";
  return { boardBlocked, needed: boardBlocked ? nextActionOf(board) : null, phases: board.phases.filter((phase) => phase.status === "blocked") };
}

export const hasBlockers = (blockers: Blockers) => blockers.boardBlocked || blockers.phases.length > 0;

export type ChecklistStep = { phase: number | null; step: string; status: string };

/** The `checklist` in the board state, skipping entries without a step name. */
export function checklistOf(board: Board): ChecklistStep[] {
  const raw = board.state.checklist;
  if (!Array.isArray(raw)) return [];
  const steps: ChecklistStep[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object") continue;
    const entry = item as Record<string, unknown>;
    if (typeof entry.step !== "string" || !entry.step.trim()) continue;
    steps.push({
      phase: typeof entry.phase === "number" ? entry.phase : null,
      step: entry.step,
      status: typeof entry.status === "string" && entry.status ? entry.status : UNKNOWN,
    });
  }
  return steps;
}

/** Phases that open by default: the current phase and every blocked or started phase. */
export function defaultOpenPhases(board: Board): Set<number> {
  const open = new Set<number>();
  const current = currentPhaseOf(board);
  if (current) open.add(current.number);
  for (const phase of board.phases) if (phase.status === "blocked" || isActivePhase(phase)) open.add(phase.number);
  return open;
}

const ACTIVE_JOB_STATES = new Set(["running", "queued"]);

export const isActiveJob = (job: Pick<BoardJob, "state">) => ACTIVE_JOB_STATES.has(job.state);

const timeOf = (iso: string | null | undefined) => {
  const value = iso ? Date.parse(iso) : Number.NaN;
  return Number.isFinite(value) ? value : 0;
};

/** Plan order, oldest first: by phase with unphased jobs last, then by creation time, then by ID. */
export function sortBoardJobs(jobs: readonly BoardJob[]): BoardJob[] {
  const phaseRank = (job: BoardJob) => job.phase ?? Number.POSITIVE_INFINITY;
  const byPhase = (a: BoardJob, b: BoardJob) => (phaseRank(a) === phaseRank(b) ? 0 : phaseRank(a) < phaseRank(b) ? -1 : 1);
  return [...jobs].sort((a, b) => byPhase(a, b) || timeOf(a.created_at) - timeOf(b.created_at) || a.id.localeCompare(b.id));
}

export function jobTone(state: string): Tone {
  switch (state) {
    case "succeeded":
      return "success";
    case "failed":
      return "destructive";
    case "queued":
    case "interrupted":
      return "warning";
    case "running":
      return "primary";
    default:
      return "muted";
  }
}

export function phaseLabel(phases: readonly BoardPhase[], number: number | null): string {
  if (number == null) return "Whole board";
  const phase = phases.find((item) => item.number === number);
  return phase ? `Phase ${number}: ${phase.title}` : `Phase ${number}`;
}

/** "<agent> · <phase label>" for a phase job; a job with no phase uses its title in place of the phase label. */
export function boardJobHeading(job: BoardJob, phases: readonly BoardPhase[]): string {
  const agent = job.agent || UNKNOWN;
  const title = job.title?.trim();
  return job.phase == null && title ? `${agent} · ${title}` : `${agent} · ${phaseLabel(phases, job.phase)}`;
}

/** The worker identity: "<agent> · <job title>", or "<agent> · <phase label>" when the job has no title. */
export function workerLabel(job: BoardJob, phases: readonly BoardPhase[]): string {
  return `${job.agent || UNKNOWN} · ${job.title?.trim() || phaseLabel(phases, job.phase)}`;
}

/** Board jobs by ID, so a post can name the worker that wrote it. */
export type BoardJobIndex = ReadonlyMap<string, BoardJob>;

export const indexBoardJobs = (jobs: readonly BoardJob[] | null | undefined): BoardJobIndex => new Map((jobs ?? []).map((job) => [job.id, job]));

/** The board job that wrote a post, or null when the author is not a job on this board. */
export function postJob(post: Pick<BoardPost, "author_job_id">, jobs: BoardJobIndex | undefined): BoardJob | null {
  return (post.author_job_id && jobs?.get(post.author_job_id)) || null;
}

const POST_KIND_TONE: Record<string, Tone> = { decision: "primary", question: "warning", answer: "primary", result: "success", review: "primary", handoff: "primary" };

/** The badge tone of a post kind; a kind with no entry reads as muted. */
export const postKindTone = (kind: string): Tone => POST_KIND_TONE[kind] ?? "muted";

const AUTHOR_NAMES: Record<string, string> = { coordinator: "Coordinator", user: "User" };

/** A stable filter key for a post author: `job:<id>` for a job, else the author kind. */
export const authorKey = (post: Pick<BoardPost, "author_kind" | "author_job_id">) => (post.author_job_id ? `job:${post.author_job_id}` : post.author_kind);

/** The worker label for a post by a known board job, else "job <id>" or the author kind. */
export function authorLabel(post: Pick<BoardPost, "author_kind" | "author_job_id">, jobs?: BoardJobIndex, phases: readonly BoardPhase[] = []): string {
  const job = postJob(post, jobs);
  if (job) return workerLabel(job, phases);
  if (post.author_job_id) return `job ${post.author_job_id}`;
  return AUTHOR_NAMES[post.author_kind] ?? (post.author_kind || UNKNOWN);
}

const PREVIEW_CHARS = 160;

/** The first line with text, without Markdown heading or list marks, cut to 160 characters. */
export function postPreview(body: string): string {
  const line = body
    .split("\n")
    .map((item) => item.trim())
    .find((item) => item && !/^(```|---+|\*\*\*+)$/.test(item));
  if (!line) return "Empty post";
  const text = line.replace(/^(#{1,6}\s+|[-*+]\s+|>\s*)/, "");
  return text.length > PREVIEW_CHARS ? `${text.slice(0, PREVIEW_CHARS - 1)}…` : text;
}

export const ALL = "all";
export const WHOLE_BOARD = "board";

export type PostFilter = { phase: string; author: string; kind: string };
export type PostOrder = "newest" | "oldest";

export function filterPosts(posts: readonly BoardPost[], filter: PostFilter, order: PostOrder): BoardPost[] {
  const kept = posts.filter((post) => {
    if (filter.phase !== ALL && (filter.phase === WHOLE_BOARD ? post.phase !== null : String(post.phase) !== filter.phase)) return false;
    if (filter.author !== ALL && authorKey(post) !== filter.author) return false;
    return filter.kind === ALL || post.kind === filter.kind;
  });
  return kept.sort((a, b) => (order === "newest" ? b.id - a.id : a.id - b.id));
}

export type PostFilterOptions = { phases: number[]; hasBoardPosts: boolean; authors: { key: string; label: string }[]; kinds: string[] };

export function postFilterOptions(posts: readonly BoardPost[], jobs?: BoardJobIndex, boardPhases: readonly BoardPhase[] = []): PostFilterOptions {
  const phases = new Set<number>();
  const authors = new Map<string, string>();
  const kinds = new Set<string>();
  let hasBoardPosts = false;
  for (const post of posts) {
    if (post.phase === null) hasBoardPosts = true;
    else phases.add(post.phase);
    authors.set(authorKey(post), authorLabel(post, jobs, boardPhases));
    kinds.add(post.kind);
  }
  return {
    phases: [...phases].sort((a, b) => a - b),
    hasBoardPosts,
    authors: [...authors.entries()].map(([key, label]) => ({ key, label })).sort((a, b) => a.label.localeCompare(b.label)),
    kinds: [...kinds].sort(),
  };
}

/** The newest post by the Coordinator, or null. */
export function latestCoordinatorPost(posts: readonly BoardPost[]): BoardPost | null {
  let latest: BoardPost | null = null;
  for (const post of posts) if (post.author_kind === "coordinator" && (!latest || post.id > latest.id)) latest = post;
  return latest;
}

/** "5 minutes ago", or the raw value when it is not a date. */
export function formatAgo(iso: string, nowMs: number): string {
  return formatRelativeFromServer(iso, nowMs, 0);
}

/** The exact local time for a hover title, or the raw value when it is not a date. */
export function formatExact(iso: string): string {
  const value = Date.parse(iso);
  if (!Number.isFinite(value)) return iso;
  return new Date(value).toLocaleString("en-US", { dateStyle: "medium", timeStyle: "long" });
}
