import { ChevronRight } from "lucide-react";
import { useEffect, useState } from "react";
import { cn } from "@/lib/utils";
import type { answerSessionAsk as AnswerSessionAsk, BoardSummary, CoordinatorProgress, Overview, OverviewActiveJob, SessionAsk, SessionAsks, Step } from "../api";
import { DashboardApiError } from "../api";
import { BoardList } from "../components/BoardList";
import { CoordinatorProgressCard } from "../components/CoordinatorProgressCard";
import { InAppLink } from "../components/InAppLink";
import { SessionAskCard } from "../components/SessionAskCard";
import { BADGE_TONE, Badge } from "../components/ui/badge";
import { useAnswerSessionAsk, useSessionAsks } from "../hooks/queries";
import { type AttentionItem, attentionItems } from "../lib/attention";
import { openBoards } from "../lib/board";
import { formatReasoning, type JobStateTone, jobStateTone, normalizePathCompare, pathFolderName } from "../lib/jobs";
import {
  closesInText,
  elapsedMs,
  formatDurationCompact,
  formatRelativeFromServer,
  isBoardBlocked,
  isNearTimeout,
  planBoard,
  planConsolePath,
  serverClockOffsetMs,
  timeLeftMs,
} from "../lib/overview";
import { boardPath, jobPath } from "../router";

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
    <tr className="h-9 border-t border-border">
      <td className="py-1 pr-3">
        <a
          href={href}
          onClick={(e) => handleLinkClick(e, href, onNavigate)}
          className={cn("inline-flex flex-col font-medium text-foreground hover:text-primary hover:underline", job.title ? "max-w-[16rem]" : "max-w-[10rem]")}
        >
          {job.title && (
            <span title={job.title} className="truncate text-sm">
              {job.title}
            </span>
          )}
          <span title={job.id} className={cn("truncate font-mono text-xs", job.title && "text-muted-foreground")}>
            {job.id}
          </span>
        </a>
      </td>
      <td className="py-1 pr-3 whitespace-nowrap">
        <Badge tone={BADGE_TONE[tone]} className={cn("gap-1.5 font-medium", tone === "muted" && "text-muted-foreground")}>
          <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateToneDotClass(tone))} />
          <span>{formatActiveState(job.state)}</span>
        </Badge>
      </td>
      <td className="max-w-48 truncate py-1 pr-3" title={job.agent || undefined}>
        {job.agent || "-"}
      </td>
      <td className="py-1 pr-3 whitespace-nowrap">{job.target || "-"}</td>
      <td className="py-1 pr-3 whitespace-nowrap">{formatReasoning(job.effective_reasoning)}</td>
      <td className="py-1 pr-3 tabular-nums whitespace-nowrap">{elapsed}</td>
      <td className="py-1 pr-3">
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
      <td className="py-1 tabular-nums whitespace-nowrap">
        <span className="inline-flex items-center gap-1.5">
          <span>{left}</span>
          {nearTimeout && (
            <>
              {" "}
              <span className="rounded-full bg-warning-surface px-2 py-0.5 text-xs font-medium text-warning-foreground">Near timeout</span>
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

const ACTION_LINK = "inline-flex items-center gap-0.5 text-sm font-medium text-primary underline-offset-4 hover:underline active:scale-[0.97] motion-reduce:active:scale-100";

/** Open console, and Open board when exactly one unfinished board belongs to the plan's repository. */
function PlanLinks({ snapshot, boards, onNavigate }: { snapshot: CoordinatorProgress; boards: BoardSummary[] | null; onNavigate: (path: string) => void }) {
  const board = planBoard(boards, snapshot);
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
      <InAppLink href={planConsolePath(snapshot)} onNavigate={onNavigate} className={ACTION_LINK}>
        Open console <span className="sr-only">for {snapshot.title}</span>
        <ChevronRight aria-hidden="true" className="size-4" />
      </InAppLink>
      {board && (
        <InAppLink href={boardPath(board.id)} onNavigate={onNavigate} className={ACTION_LINK}>
          Open board <span className="sr-only">{board.slug}</span>
          <ChevronRight aria-hidden="true" className="size-4" />
        </InAppLink>
      )}
    </div>
  );
}

function NowRunningCard({
  overview,
  loading,
  error,
  boards,
  nowMs,
  offsetMs,
  onNavigate,
  onCloseProgress,
}: {
  overview: Overview | null;
  loading: boolean;
  boards: BoardSummary[] | null;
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
    <section aria-labelledby="now-running-heading" className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <h2 id="now-running-heading" className="text-lg font-semibold tracking-tight">
          Now running
        </h2>
        <a
          href="/dashboard/jobs?state=running"
          onClick={(e) => handleLinkClick(e, "/dashboard/jobs?state=running", onNavigate)}
          className="text-sm font-medium text-primary hover:underline active:scale-[0.97] motion-reduce:active:scale-100"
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
                  <summary className="flex cursor-pointer select-none items-center gap-1.5 list-none py-1.5 text-sm font-medium text-foreground [&::-webkit-details-marker]:hidden">
                    <ChevronRight aria-hidden="true" className="size-4 shrink-0 transition-transform group-open/jobs:rotate-90" />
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
                actions={<PlanLinks snapshot={snapshot} boards={boards} onNavigate={onNavigate} />}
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

const WORKER_CLOSE_HINT = "The question times out at this time if nobody answers it.";

const SECTION_HEADING = "text-lg font-semibold tracking-tight";

/** The failure kind and the first error line, or "Cause unknown" when the server reports neither. */
function FailureCause({ kind, errorHead }: { kind: string | null; errorHead: string | null | undefined }) {
  if (!kind && !errorHead) return <span className="min-w-0 flex-1 truncate">Cause unknown</span>;
  return (
    <span className="min-w-0 flex-1 truncate" title={errorHead ?? undefined}>
      <span className="font-medium">Cause:</span> {kind && <span className="rounded bg-destructive/12 px-1.5 py-0.5 text-xs font-semibold text-error-foreground">{kind}</span>}
      {kind && errorHead ? " " : null}
      {errorHead}
    </span>
  );
}

/** One job that waits for the user: status, agent, title, age, the question or time left, and a Details link. */
function WaitingJobItem({
  status,
  job,
  age,
  aside,
  children,
  onNavigate,
}: {
  status: string;
  job: OverviewActiveJob;
  age: string;
  aside?: React.ReactNode;
  children?: React.ReactNode;
  onNavigate: (path: string) => void;
}) {
  const root = job.repo_root || job.project_root;
  return (
    <li className="flex max-w-[720px] flex-col gap-1.5 rounded-md bg-warning-surface p-3 text-sm text-warning-foreground ring-1 ring-warning/25">
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
        <span className="flex min-w-0 flex-wrap items-center gap-x-2">
          <span className="text-xs font-semibold uppercase tracking-wide">{status}</span>
          <span className="min-w-0 break-all font-medium text-foreground">{job.agent || "Agent not set"}</span>
          {root && (
            <span title={root} className="truncate font-mono text-xs">
              {pathFolderName(root)}
            </span>
          )}
        </span>
        {aside}
      </div>
      {job.title && <p className="break-words font-medium text-foreground">{job.title}</p>}
      {children}
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
        <span className="min-w-0 text-xs text-muted-foreground">
          <span className="font-mono [overflow-wrap:anywhere]">{job.id}</span>
          {job.target ? ` · ${job.target}` : ""} · <span className="tabular-nums">{age}</span>
        </span>
        <InAppLink href={jobPath(job.id)} onNavigate={onNavigate} className={ACTION_LINK}>
          Details <span className="sr-only">for job {job.id}</span>
          <ChevronRight aria-hidden="true" className="size-4" />
        </InAppLink>
      </div>
    </li>
  );
}

/** Asks, job questions, and near timeouts in the order of `attentionItems`, which also gives the sidebar count. */
function WaitingSection({
  overview,
  loading,
  error,
  sessionAsks,
  onAnswerSessionAsk,
  nowMs,
  offsetMs,
  onNavigate,
}: {
  overview: Overview | null;
  loading: boolean;
  error: string | null;
  sessionAsks: SessionAsk[];
  onAnswerSessionAsk: (id: string, body: Parameters<typeof AnswerSessionAsk>[1]) => Promise<unknown>;
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
}) {
  const [answeredElsewhere, setAnsweredElsewhere] = useState<string[]>([]);
  const missingAnsweredAsks = answeredElsewhere.filter((id) => !sessionAsks.some((ask) => ask.id === id));
  const hasData = overview !== null;
  const active = overview?.active ?? [];
  const items = attentionItems(sessionAsks, active, nowMs + offsetMs);
  const isEmpty = items.length === 0 && missingAnsweredAsks.length === 0;
  const asksById = new Map(sessionAsks.map((ask) => [`ask:${ask.id}`, ask]));
  const jobsById = new Map<string, OverviewActiveJob>(active.flatMap((job) => [[`question:${job.id}`, job] as const, [`timeout:${job.id}`, job] as const]));
  const closesIn = (deadlineAt: string | null | undefined) => closesInText(timeLeftMs(deadlineAt, nowMs, offsetMs));

  const renderItem = (item: AttentionItem) => {
    const ask = asksById.get(item.id);
    if (ask) {
      return (
        <li key={item.id}>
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
    const job = jobsById.get(item.id);
    if (!job) return null;
    const age = job.started_at ? `Started ${formatRelativeFromServer(job.started_at, nowMs, offsetMs)}` : `Created ${formatRelativeFromServer(job.created_at, nowMs, offsetMs)}`;
    if (item.kind === "timeout") {
      return (
        <WaitingJobItem
          key={item.id}
          status="Near timeout"
          job={job}
          age={age}
          aside={<span className="shrink-0 font-semibold tabular-nums">{formatDurationCompact(timeLeftMs(job.deadline_at, nowMs, offsetMs))} left</span>}
          onNavigate={onNavigate}
        />
      );
    }
    const closes = closesIn(item.deadlineAt);
    return (
      <WaitingJobItem
        key={item.id}
        status="Pending question"
        job={job}
        age={age}
        aside={
          closes ? (
            <span title={WORKER_CLOSE_HINT} className="shrink-0 text-sm font-medium tabular-nums">
              {closes}
            </span>
          ) : null
        }
        onNavigate={onNavigate}
      >
        <p className="line-clamp-3 break-words font-medium text-foreground">{job.pending_question?.text}</p>
      </WaitingJobItem>
    );
  };

  const collapsed = hasData && isEmpty && !error;
  return (
    <section aria-labelledby="waiting-heading" className={collapsed ? "flex flex-wrap items-baseline gap-x-3" : "flex flex-col gap-2"}>
      <h2 id="waiting-heading" className={SECTION_HEADING}>
        Waiting for you
      </h2>
      <CardError error={error} hasData={hasData} />
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading attention items…
        </p>
      )}
      {hasData && isEmpty && <p className="text-sm text-muted-foreground">Nothing waits for you.</p>}
      {missingAnsweredAsks.length > 0 && (
        <ul className="flex max-w-[720px] flex-col gap-2">
          {missingAnsweredAsks.map((id) => (
            <li key={`answered-session-ask-${id}`} role="status" className="rounded-md bg-warning-surface p-3 text-sm font-medium text-foreground ring-1 ring-warning/25">
              Answered elsewhere
            </li>
          ))}
        </ul>
      )}
      {items.length > 0 && (
        <ul aria-label="Waiting items" className="flex flex-col gap-2">
          {items.map(renderItem)}
        </ul>
      )}
    </section>
  );
}

const FAILURE_ROW_LIMIT = 3;
const FAILED_PATH = "/dashboard/jobs?state=failed";

function RecentFailuresSection({
  overview,
  loading,
  error,
  nowMs,
  offsetMs,
  onNavigate,
}: {
  overview: Overview | null;
  loading: boolean;
  error: string | null;
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
}) {
  const hasData = overview !== null;
  const total = overview?.recent_failures.count ?? 0;
  const jobs = overview?.recent_failures.jobs.slice(0, FAILURE_ROW_LIMIT) ?? [];
  const none = hasData && total === 0 && jobs.length === 0;
  return (
    <section aria-labelledby="failures-heading" className={none && !error ? "flex flex-wrap items-baseline gap-x-3" : "flex flex-col gap-2"}>
      <div className="flex items-baseline justify-between gap-2">
        <h2 id="failures-heading" className={SECTION_HEADING}>
          Recent failures
        </h2>
        {total > 0 && (
          <InAppLink href={FAILED_PATH} onNavigate={onNavigate} className="text-sm font-medium text-error-foreground tabular-nums hover:underline">
            {count(total)} failed in last 24h
          </InAppLink>
        )}
      </div>
      <CardError error={error} hasData={hasData} />
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading failures…
        </p>
      )}
      {none && <p className="text-sm text-muted-foreground">No failures in the last 24 hours.</p>}
      {jobs.length > 0 && (
        <ul className="flex flex-col divide-y divide-border rounded-lg bg-card px-3 shadow-card">
          {jobs.map((job) => (
            <li key={job.id} className="flex h-9 min-w-0 items-center gap-3 text-sm">
              {job.title && (
                <span title={job.title} className="min-w-0 max-w-[30%] truncate font-medium">
                  {job.title}
                </span>
              )}
              <span title={job.id} className="min-w-0 max-w-[20%] truncate font-mono text-xs">
                {job.id}
              </span>
              <span className="shrink-0 text-muted-foreground max-md:hidden">
                {job.agent || "Agent not set"}
                {job.target ? ` · ${job.target}` : ""}
              </span>
              <FailureCause kind={job.failure_kind} errorHead={job.error_head} />
              <span className="shrink-0 text-xs text-muted-foreground tabular-nums max-sm:hidden">Finished {formatRelativeFromServer(job.finished_at, nowMs, offsetMs)}</span>
              <InAppLink href={jobPath(job.id)} onNavigate={onNavigate} className={cn(ACTION_LINK, "shrink-0")}>
                Details <span className="sr-only">for job {job.id}</span>
                <ChevronRight aria-hidden="true" className="size-4" />
              </InAppLink>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function CountItem({ label, value, tone, children }: { label: string; value: string; tone?: "destructive"; children?: React.ReactNode }) {
  return (
    <div className="flex items-center gap-1.5 whitespace-nowrap">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className={cn("font-semibold tabular-nums", tone ? "text-error-foreground" : "text-foreground")}>{value}</dd>
      {children && <dd>{children}</dd>}
    </div>
  );
}

/** Running plans, failures in the last 24 hours, and boards that are not done, on one line. */
function CountsLine({
  overview,
  overviewLoading,
  boards,
  boardsLoading,
}: {
  overview: Overview | null;
  overviewLoading: boolean;
  boards: BoardSummary[] | null;
  boardsLoading?: boolean;
}) {
  const missing = (loading: boolean | undefined) => (loading ? "Loading…" : "Unknown");
  const runningPlans = (overview?.coordinator_progress ?? []).filter((snapshot) => snapshot.finished_at === null).length;
  const failures = overview?.recent_failures.count ?? 0;
  const blocked = (boards ?? []).filter((board) => isBoardBlocked(board.status)).length;

  return (
    <section aria-label="Summary">
      <dl className="flex min-h-8 flex-wrap items-center gap-x-4 text-sm">
        <CountItem label="Running plans" value={overview ? count(runningPlans) : missing(overviewLoading)} />
        <CountItem label="Errors in 24 h" value={overview ? count(failures) : missing(overviewLoading)} tone={failures > 0 ? "destructive" : undefined} />
        <CountItem label="Active boards" value={boards ? count(openBoards(boards).length) : missing(boardsLoading)}>
          {blocked > 0 && (
            <span className="rounded bg-warning-surface px-1.5 py-0.5 text-xs font-medium text-warning-foreground ring-1 ring-warning/40">{count(blocked)} blocked</span>
          )}
        </CountItem>
      </dl>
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

  return (
    <main className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 p-4 sm:p-6">
      <h1 className="text-2xl font-semibold tracking-tight">Overview</h1>

      <CountsLine overview={overview} overviewLoading={overviewLoading} boards={boards} boardsLoading={boardsLoading} />

      <WaitingSection
        overview={overview}
        loading={overviewLoading}
        error={overviewError}
        sessionAsks={sessionAsks}
        onAnswerSessionAsk={(id, body) => answerAsk({ id, body })}
        nowMs={nowMs}
        offsetMs={offsetMs}
        onNavigate={onNavigate}
      />

      <RecentFailuresSection overview={overview} loading={overviewLoading} error={overviewError} nowMs={nowMs} offsetMs={offsetMs} onNavigate={onNavigate} />

      <NowRunningCard
        overview={overview}
        loading={overviewLoading}
        error={overviewError}
        boards={boards}
        nowMs={nowMs}
        offsetMs={offsetMs}
        onNavigate={onNavigate}
        onCloseProgress={onCloseProgress}
      />

      <BoardList boards={boards} loading={boardsLoading} error={boardsError} headingLevel={2} onNavigate={onNavigate} />
    </main>
  );
}
