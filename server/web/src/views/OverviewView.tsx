import { ChevronRight } from "lucide-react";
import { useEffect, useState } from "react";
import { cn } from "@/lib/utils";
import type {
  answerSessionAsk as AnswerSessionAsk,
  BoardSummary,
  CoordinatorProgress,
  Overview,
  OverviewActiveJob,
  OverviewFailureJob,
  SessionAsk,
  SessionAsks,
  Step,
} from "../api";
import { DashboardApiError } from "../api";
import { CoordinatorProgressCard } from "../components/CoordinatorProgressCard";
import { SessionAskCard } from "../components/SessionAskCard";
import { useAnswerSessionAsk, useSessionAsks } from "../hooks/queries";
import { formatReasoning, type JobStateTone, jobStateTone, normalizePathCompare, pathFolderName } from "../lib/jobs";
import {
  type AttentionPath,
  closesInText,
  elapsedMs,
  formatDurationCompact,
  formatRelativeFromServer,
  groupAttention,
  isNearTimeout,
  serverClockOffsetMs,
  timeLeftMs,
} from "../lib/overview";
import { jobPath } from "../router";
import { BoardList } from "./BoardsView";

export type OverviewViewProps = {
  overview: Overview | null;
  overviewFetchedAt?: number;
  overviewLoading: boolean;
  overviewError: string | null;
  boards: BoardSummary[] | null;
  boardsLoading?: boolean;
  boardsError?: string | null;
  /** Removes a Coordinator progress snapshot on the server. */
  onCloseProgress?: (snapshot: CoordinatorProgress) => Promise<unknown>;
  onNavigate: (path: string) => void;
  nowMs?: number;
  /** Replaces the session ask loader and the answer call, for tests. */
  loadSessionAsks?: (signal?: AbortSignal) => Promise<SessionAsks>;
  answerSessionAsk?: typeof AnswerSessionAsk;
};

const TICK_MS = 1000;
const count = (value: number) => value.toLocaleString();

/** Current client time, ticking once per second only while active jobs, open session questions, or unfinished Coordinator runs exist and the tab is visible. */
function useNow(active: boolean, overrideNowMs?: number): number {
  const [now, setNow] = useState(() => overrideNowMs ?? Date.now());
  useEffect(() => {
    if (overrideNowMs !== undefined || !active) return;
    let timer: ReturnType<typeof setInterval> | null = null;
    const stop = () => {
      if (timer !== null) clearInterval(timer);
      timer = null;
    };
    const sync = () => {
      stop();
      if (document.visibilityState === "hidden") return;
      setNow(Date.now());
      timer = setInterval(() => setNow(Date.now()), TICK_MS);
    };
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => {
      document.removeEventListener("visibilitychange", sync);
      stop();
    };
  }, [active, overrideNowMs]);
  return overrideNowMs ?? now;
}

function handleLinkClick(event: React.MouseEvent<HTMLAnchorElement>, href: string, onNavigate: (path: string) => void) {
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
  event.preventDefault();
  onNavigate(href);
}

function stateToneDotClass(tone: JobStateTone): string {
  switch (tone) {
    case "success":
      return "bg-success";
    case "destructive":
      return "bg-destructive";
    case "warning":
      return "bg-warning";
    case "primary":
      return "bg-primary";
    case "muted":
      return "bg-muted-foreground";
  }
}

function stateBadgeClass(tone: JobStateTone): string {
  switch (tone) {
    case "success":
      return "bg-success/12 text-success";
    case "destructive":
      return "bg-error-surface text-error-foreground";
    case "warning":
      return "bg-warning-surface text-warning-foreground";
    case "primary":
      return "bg-primary/12 text-primary";
    case "muted":
      return "bg-muted text-muted-foreground";
  }
}

function formatActiveState(state: string): string {
  switch (state) {
    case "running":
      return "Running";
    case "queued":
      return "Queued";
    default:
      return state ? state[0].toUpperCase() + state.slice(1) : "-";
  }
}

function CardError({ error, hasData }: { error: string | null; hasData: boolean }) {
  if (!error) return null;
  return (
    <div className="callout callout-error" role="alert">
      {hasData ? `Refresh failed: ${error}` : error}
    </div>
  );
}

function ActiveJobRow({ job, nowMs, offsetMs, onNavigate }: { job: OverviewActiveJob; nowMs: number; offsetMs: number; onNavigate: (path: string) => void }) {
  const href = jobPath(job.id);
  const tone = jobStateTone(job.state);
  const elapsed = formatDurationCompact(elapsedMs(job.started_at, nowMs, offsetMs));
  const hasTimeout = job.timeout_s > 0 && job.deadline_at !== null;
  const left = hasTimeout ? formatDurationCompact(timeLeftMs(job.deadline_at, nowMs, offsetMs)) : "-";
  const nearTimeout = isNearTimeout(job, nowMs, offsetMs);
  return (
    <tr className="border-t border-border">
      <td className="py-2.5 pr-3">
        <a
          href={href}
          onClick={(e) => handleLinkClick(e, href, onNavigate)}
          className="inline-flex max-w-[10rem] items-center font-medium text-foreground hover:text-primary hover:underline"
        >
          <span title={job.id} className="truncate font-mono text-xs">
            {job.id}
          </span>
        </a>
      </td>
      <td className="py-2.5 pr-3 whitespace-nowrap">
        <span className={cn("inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-xs font-medium", stateBadgeClass(tone))}>
          <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateToneDotClass(tone))} />
          <span>{formatActiveState(job.state)}</span>
        </span>
      </td>
      <td className="py-2.5 pr-3 whitespace-nowrap">{job.agent || "-"}</td>
      <td className="py-2.5 pr-3 whitespace-nowrap">{job.target || "-"}</td>
      <td className="py-2.5 pr-3 whitespace-nowrap">{formatReasoning(job.effective_reasoning)}</td>
      <td className="py-2.5 pr-3 tabular-nums whitespace-nowrap">{elapsed}</td>
      <td className="py-2.5 pr-3">
        {job.steps ? (
          <div className="flex min-w-0 items-center gap-1.5">
            <span className="shrink-0 tabular-nums font-medium">
              {job.steps.done}/{job.steps.total}
            </span>
            {job.steps.current && (
              <>
                {" "}
                <span title={job.steps.current} className="max-w-[12rem] truncate text-xs text-muted-foreground">
                  {job.steps.current}
                </span>
              </>
            )}
          </div>
        ) : (
          <span className="text-muted-foreground">-</span>
        )}
      </td>
      <td className="py-2.5 tabular-nums whitespace-nowrap">
        <span className="inline-flex items-center gap-1.5">
          <span>{left}</span>
          {nearTimeout && (
            <>
              {" "}
              <span className="rounded-full bg-warning-surface px-2 py-0.5 text-[11px] font-medium text-warning-foreground">Near timeout</span>
            </>
          )}
        </span>
      </td>
    </tr>
  );
}

const ACTIVE_JOB_COLUMNS = ["Job", "State", "Agent", "Target", "Reasoning", "Elapsed", "Steps", "Left"];

function ActiveJobsTable({
  label,
  jobs,
  nowMs,
  offsetMs,
  onNavigate,
}: {
  label: string;
  jobs: readonly OverviewActiveJob[];
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
}) {
  return (
    <div className="overflow-x-auto">
      <table aria-label={label} className="w-full text-left text-sm">
        <thead className="text-muted-foreground">
          <tr>
            {ACTIVE_JOB_COLUMNS.map((column, index) => (
              <th key={column} scope="col" className={cn("py-2 font-medium", index < ACTIVE_JOB_COLUMNS.length - 1 && "pr-3")}>
                {column}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {jobs.map((job) => (
            <ActiveJobRow key={job.id} job={job} nowMs={nowMs} offsetMs={offsetMs} onNavigate={onNavigate} />
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** The phase number of a `phase-<NN>` last branch segment, else null. */
function branchPhase(branch: string | null | undefined): number | null {
  const match = branch
    ?.split("/")
    .pop()
    ?.match(/^phase-(\d+)$/);
  return match ? Number(match[1]) : null;
}

/** The phase number of a step titled `Phase <N>`, else null. */
function stepPhase(title: string): number | null {
  const match = title.match(/^Phase (\d+)\b/);
  return match ? Number(match[1]) : null;
}

/**
 * The step that owns a job, or -1 for the card-level table. First match wins: the step titled `Phase <N>`
 * for a `phase-<NN>` branch, the only `in_progress` step, the first `pending` step when none is in progress.
 */
function placeJob(steps: readonly Step[], job: OverviewActiveJob): number {
  const phase = branchPhase(job.branch);
  if (phase !== null) {
    const index = steps.findIndex((step) => stepPhase(step.title) === phase);
    if (index >= 0) return index;
  }
  const inProgress = steps.filter((step) => step.status === "in_progress");
  if (inProgress.length === 1) return steps.indexOf(inProgress[0]);
  return inProgress.length === 0 ? steps.findIndex((step) => step.status === "pending") : -1;
}

type CoordinatorGroup = { snapshot: CoordinatorProgress; stepJobs: Map<number, OverviewActiveJob[]>; cardJobs: OverviewActiveJob[] };

/**
 * Gives each job to the first card with an `in_progress` or `pending` step and the same project root, else to the
 * first such card whose main repository root equals the job's; the rest are unmatched.
 */
function groupActiveJobs(snapshots: readonly CoordinatorProgress[], active: readonly OverviewActiveJob[]): { groups: CoordinatorGroup[]; unmatched: OverviewActiveJob[] } {
  const groups = snapshots.map((snapshot) => ({ snapshot, stepJobs: new Map<number, OverviewActiveJob[]>(), cardJobs: [] as OverviewActiveJob[] }));
  const eligible = groups.filter((g) => g.snapshot.steps.some((step) => step.status === "in_progress" || step.status === "pending"));
  const findBy = (path: string | null | undefined, key: (snapshot: CoordinatorProgress) => string | null | undefined) => {
    if (!path) return undefined;
    const root = normalizePathCompare(path);
    return eligible.find((g) => {
      const value = key(g.snapshot);
      return value ? normalizePathCompare(value) === root : false;
    });
  };
  const unmatched: OverviewActiveJob[] = [];
  for (const job of active) {
    const group = findBy(job.project_root, (s) => s.repo_root) ?? findBy(job.repo_root, (s) => s.main_repo_root);
    if (!group) {
      unmatched.push(job);
      continue;
    }
    const index = placeJob(group.snapshot.steps, job);
    if (index < 0) group.cardJobs.push(job);
    else group.stepJobs.set(index, [...(group.stepJobs.get(index) ?? []), job]);
  }
  return { groups, unmatched };
}

function NowRunningCard({
  overview,
  loading,
  error,
  nowMs,
  offsetMs,
  onNavigate,
  onCloseProgress,
}: {
  overview: Overview | null;
  loading: boolean;
  error: string | null;
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
  onCloseProgress?: (snapshot: CoordinatorProgress) => Promise<unknown>;
}) {
  const hasData = overview !== null;
  const active = overview?.active ?? [];
  const snapshots = overview?.coordinator_progress ?? [];
  const { groups, unmatched } = groupActiveJobs(snapshots, active);
  // Keyed by repository root so the state survives refreshes and anchor step changes.
  const [closedJobTables, setClosedJobTables] = useState<ReadonlySet<string>>(() => new Set());
  const [closeError, setCloseError] = useState<string | null>(null);

  const setJobsOpen = (key: string, open: boolean) =>
    setClosedJobTables((prev) => {
      if (open !== prev.has(key)) return prev;
      const next = new Set(prev);
      if (open) next.delete(key);
      else next.add(key);
      return next;
    });

  const closeCard = (snapshot: CoordinatorProgress) => {
    if (!onCloseProgress) return;
    setCloseError(null);
    onCloseProgress(snapshot).catch((err: unknown) => setCloseError(err instanceof Error ? err.message : "Could not close the progress card."));
  };

  return (
    <section aria-labelledby="now-running-heading" className="flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card">
      <div className="flex items-center justify-between gap-2">
        <h2 id="now-running-heading" className="text-lg font-semibold tracking-tight">
          Now running
        </h2>
        <a
          href="/dashboard/jobs?state=running"
          onClick={(e) => handleLinkClick(e, "/dashboard/jobs?state=running", onNavigate)}
          className="text-xs font-medium text-primary hover:underline active:scale-[0.97] motion-reduce:active:scale-100"
        >
          View console
        </a>
      </div>
      <CardError error={error} hasData={hasData} />
      {closeError && (
        <div className="callout callout-error" role="alert">
          {closeError}
        </div>
      )}
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading active jobs…
        </p>
      )}
      {hasData && active.length === 0 && snapshots.length === 0 && <p className="text-sm text-muted-foreground">No jobs are running.</p>}
      {groups.length > 0 && (
        <div className="flex flex-col gap-3">
          {groups.map(({ snapshot, stepJobs, cardJobs }) => {
            const repoKey = normalizePathCompare(snapshot.repo_root);
            // A wave phase table and the card-level table keep their own state; the table that follows the active step keeps the repository's.
            const stepKey = (step: Step, jobs: readonly OverviewActiveJob[]) => {
              const phase = stepPhase(step.title);
              return phase !== null && jobs.some((job) => branchPhase(job.branch) === phase) ? `${repoKey}\nphase-${phase}` : repoKey;
            };
            const jobsTable = (label: string, jobs: readonly OverviewActiveJob[], jobsKey: string) =>
              jobs.length > 0 ? (
                <details className="group/jobs" open={!closedJobTables.has(jobsKey)} onToggle={(e) => setJobsOpen(jobsKey, e.currentTarget.open)}>
                  <summary className="flex cursor-pointer select-none items-center gap-1.5 list-none py-1.5 text-xs font-medium text-muted-foreground [&::-webkit-details-marker]:hidden">
                    <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 transition-transform group-open/jobs:rotate-90" />
                    <span>Jobs {jobs.length}</span>
                  </summary>
                  <ActiveJobsTable label={label} jobs={jobs} nowMs={nowMs} offsetMs={offsetMs} onNavigate={onNavigate} />
                </details>
              ) : null;
            return (
              <CoordinatorProgressCard
                key={snapshot.repo_root}
                snapshot={snapshot}
                nowMs={nowMs}
                offsetMs={offsetMs}
                onClose={onCloseProgress ? () => closeCard(snapshot) : undefined}
                renderStepChildren={(step, index) => {
                  const jobs = stepJobs.get(index) ?? [];
                  return jobsTable(`${step.title} jobs`, jobs, stepKey(step, jobs));
                }}
                footer={jobsTable(`${snapshot.title} jobs`, cardJobs, `${repoKey}\ncard`)}
              />
            );
          })}
        </div>
      )}
      {unmatched.length > 0 && <ActiveJobsTable label="Now running jobs" jobs={unmatched} nowMs={nowMs} offsetMs={offsetMs} onNavigate={onNavigate} />}
    </section>
  );
}

type AttentionItem =
  | { kind: "session"; ask: SessionAsk }
  | { kind: "question"; job: OverviewActiveJob }
  | { kind: "timeout"; job: OverviewActiveJob }
  | { kind: "failure"; job: OverviewFailureJob };

const WORKER_CLOSE_HINT = "The question times out at this time if nobody answers it.";

/** A job groups under its main repository, so worktrees join it. A session joins the project that holds its folder. */
function attentionPath(item: AttentionItem): AttentionPath {
  if (item.kind === "session") return { path: item.ask.cwd, nest: true };
  return { path: item.job.repo_root || item.job.project_root };
}

function NeedsAttentionCard({
  overview,
  loading,
  error,
  questionJobs,
  sessionAsks,
  onAnswerSessionAsk,
  nearTimeoutJobs,
  nowMs,
  offsetMs,
  onNavigate,
}: {
  overview: Overview | null;
  loading: boolean;
  error: string | null;
  questionJobs: OverviewActiveJob[];
  sessionAsks: SessionAsk[];
  onAnswerSessionAsk: (id: string, body: Parameters<typeof AnswerSessionAsk>[1]) => Promise<unknown>;
  nearTimeoutJobs: OverviewActiveJob[];
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
}) {
  const [answeredElsewhere, setAnsweredElsewhere] = useState<string[]>([]);
  const missingAnsweredAsks = answeredElsewhere.filter((id) => !sessionAsks.some((ask) => ask.id === id));
  const hasData = overview !== null;
  const failuresCount = overview?.recent_failures.count ?? 0;
  const failureJobs = overview?.recent_failures.jobs ?? [];
  const isEmpty = hasData && questionJobs.length === 0 && sessionAsks.length === 0 && missingAnsweredAsks.length === 0 && nearTimeoutJobs.length === 0 && failuresCount === 0;
  const items: AttentionItem[] = [
    ...sessionAsks.map((ask) => ({ kind: "session" as const, ask })),
    ...questionJobs.map((job) => ({ kind: "question" as const, job })),
    ...nearTimeoutJobs.map((job) => ({ kind: "timeout" as const, job })),
    ...failureJobs.map((job) => ({ kind: "failure" as const, job })),
  ];
  const groups = groupAttention(items, attentionPath);
  const closesIn = (deadlineAt: string | null | undefined) => closesInText(timeLeftMs(deadlineAt, nowMs, offsetMs));

  const renderItem = (item: AttentionItem) => {
    if (item.kind === "session") {
      const { ask } = item;
      return (
        <li key={`session-ask-${ask.id}`}>
          <SessionAskCard
            ask={ask}
            closesIn={closesIn(ask.deadline_at)}
            onSubmit={async (body) => {
              try {
                return await onAnswerSessionAsk(ask.id, body);
              } catch (error) {
                if (error instanceof DashboardApiError && error.status === 409) setAnsweredElsewhere((ids) => [...new Set([...ids, ask.id])]);
                throw error;
              }
            }}
          />
        </li>
      );
    }
    const { job } = item;
    const href = jobPath(job.id);
    if (item.kind === "question") {
      const closes = closesIn(item.job.pending_question?.expires_at);
      return (
        <li key={`question-${job.id}`}>
          <a
            href={href}
            onClick={(e) => handleLinkClick(e, href, onNavigate)}
            className="flex flex-col gap-1 rounded-md bg-warning-surface p-3 text-sm text-warning-foreground ring-1 ring-warning/25 hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-semibold uppercase tracking-wide">Pending question</span>{" "}
              <span className="flex min-w-0 items-center gap-2">
                <span className="truncate font-mono text-xs opacity-85">{job.agent || job.id}</span>
                {closes && (
                  <>
                    {" "}
                    <span title={WORKER_CLOSE_HINT} className="shrink-0 text-xs font-medium tabular-nums">
                      {closes}
                    </span>
                  </>
                )}
              </span>
            </div>
            <p className="line-clamp-2 font-medium text-foreground">{item.job.pending_question?.text}</p>
          </a>
        </li>
      );
    }
    if (item.kind === "timeout") {
      const left = formatDurationCompact(timeLeftMs(item.job.deadline_at, nowMs, offsetMs));
      return (
        <li key={`timeout-${job.id}`}>
          <a
            href={href}
            onClick={(e) => handleLinkClick(e, href, onNavigate)}
            className="flex items-center justify-between gap-2 rounded-md bg-warning-surface p-3 text-sm text-warning-foreground ring-1 ring-warning/25 hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100"
          >
            <div className="min-w-0">
              <span className="text-xs font-semibold uppercase tracking-wide">Near timeout</span>
              <div className="truncate text-foreground">
                <span className="font-medium">{job.agent || "job"}</span> · <span className="font-mono text-xs text-muted-foreground">{job.id}</span>
              </div>
            </div>
            <span className="shrink-0 font-semibold tabular-nums">{left} left</span>
          </a>
        </li>
      );
    }
    const failure = item.job;
    const rel = formatRelativeFromServer(failure.finished_at, nowMs, offsetMs);
    return (
      <li key={`failure-${failure.id}`}>
        <a
          href={href}
          onClick={(e) => handleLinkClick(e, href, onNavigate)}
          className="flex items-center justify-between gap-2 rounded-md bg-error-surface p-3 text-sm text-error-foreground ring-1 ring-destructive/20 hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100"
        >
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium text-foreground">{failure.agent || "job"}</span>
              {failure.failure_kind && (
                <>
                  {" "}
                  <span className="rounded bg-destructive/12 px-1.5 py-0.5 text-xs font-medium">{failure.failure_kind}</span>
                </>
              )}
            </div>
            <div className="truncate text-xs text-muted-foreground">
              <span className="font-mono">{failure.id}</span>
              {failure.target ? ` · ${failure.target}` : ""}
            </div>
          </div>
          <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{rel}</span>
        </a>
      </li>
    );
  };

  return (
    <section aria-labelledby="needs-attention-heading" className="flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card">
      <div className="flex items-center justify-between gap-2">
        <h2 id="needs-attention-heading" className="text-lg font-semibold tracking-tight">
          Needs attention
        </h2>
        {failuresCount > 0 && (
          <a
            href="/dashboard/jobs?state=failed"
            onClick={(e) => handleLinkClick(e, "/dashboard/jobs?state=failed", onNavigate)}
            className="text-xs font-medium text-error-foreground hover:underline tabular-nums active:scale-[0.97] motion-reduce:active:scale-100"
          >
            {count(failuresCount)} failed in last 24h
          </a>
        )}
      </div>
      <CardError error={error} hasData={hasData} />
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading attention items…
        </p>
      )}
      {isEmpty && <p className="text-sm text-muted-foreground">Nothing needs you.</p>}
      {((hasData && !isEmpty) || sessionAsks.length > 0 || missingAnsweredAsks.length > 0) && (
        <div className="flex flex-col gap-4">
          {missingAnsweredAsks.length > 0 && (
            <ul className="flex flex-col gap-2">
              {missingAnsweredAsks.map((id) => (
                <li key={`answered-session-ask-${id}`} role="status" className="rounded-md bg-warning-surface p-3 text-sm font-medium text-foreground ring-1 ring-warning/25">
                  Answered elsewhere
                </li>
              ))}
            </ul>
          )}
          {groups.map((group) => {
            const label = group.root ? pathFolderName(group.root) : "Other";
            return (
              <div key={group.root === null ? "other" : `project-${normalizePathCompare(group.root)}`} className="flex flex-col gap-2">
                <h3 className="flex items-center justify-between gap-2 text-xs font-semibold text-muted-foreground">
                  <span title={group.root ?? "Items without a project path"} className="truncate font-mono">
                    {label}
                  </span>
                  <span className="shrink-0 tabular-nums">
                    {count(group.items.length)}
                    <span className="sr-only"> items</span>
                  </span>
                </h3>
                <ul aria-label={`${label} items`} className="flex flex-col gap-2">
                  {group.items.map((item) => renderItem(item))}
                </ul>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}

export function OverviewView({
  overview,
  overviewFetchedAt,
  overviewLoading,
  overviewError,
  boards,
  boardsLoading,
  boardsError,
  onCloseProgress,
  onNavigate,
  nowMs: overrideNowMs,
  loadSessionAsks,
  answerSessionAsk,
}: OverviewViewProps) {
  const sessionAsks = useSessionAsks({ load: loadSessionAsks }).data?.items ?? [];
  const { mutateAsync: answerAsk } = useAnswerSessionAsk({ answer: answerSessionAsk });
  const hasActive = (overview?.active.length ?? 0) > 0;
  const hasLiveRun = overview?.coordinator_progress?.some((snapshot) => snapshot.finished_at === null) ?? false;
  const nowMs = useNow(hasActive || hasLiveRun || sessionAsks.length > 0, overrideNowMs);
  const offsetMs = overview ? serverClockOffsetMs(overview.now, overviewFetchedAt ?? nowMs) : 0;

  const active = overview?.active ?? [];
  const questionJobs = active.filter((job) => job.pending_question !== null);
  const nearTimeoutJobs = active.filter((job) => isNearTimeout(job, nowMs, offsetMs));

  return (
    <main className="mx-auto flex max-w-[1600px] flex-col gap-6 p-4 sm:p-6">
      <h1 className="text-2xl font-semibold tracking-tight">Overview</h1>

      <div className="grid grid-cols-1 gap-6 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <NowRunningCard
          overview={overview}
          loading={overviewLoading}
          error={overviewError}
          nowMs={nowMs}
          offsetMs={offsetMs}
          onNavigate={onNavigate}
          onCloseProgress={onCloseProgress}
        />
        <NeedsAttentionCard
          overview={overview}
          loading={overviewLoading}
          error={overviewError}
          questionJobs={questionJobs}
          sessionAsks={sessionAsks}
          onAnswerSessionAsk={(id, body) => answerAsk({ id, body })}
          nearTimeoutJobs={nearTimeoutJobs}
          nowMs={nowMs}
          offsetMs={offsetMs}
          onNavigate={onNavigate}
        />
      </div>

      <BoardList boards={boards} loading={boardsLoading} error={boardsError} headingLevel={2} onNavigate={onNavigate} />
    </main>
  );
}
