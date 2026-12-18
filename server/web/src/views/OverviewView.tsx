import { ChevronRight, RefreshCw } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type {
  answerSessionAsk as AnswerSessionAsk,
  CoordinatorProgress,
  Overview,
  OverviewActiveJob,
  Quotas,
  SessionAsk,
  SessionAsks,
  StatsDays,
  StatsResponse,
  Step,
  TargetsResponse,
} from "../api";
import { DashboardApiError } from "../api";
import { CoordinatorProgressCard } from "../components/CoordinatorProgressCard";
import { DashboardRow } from "../components/dashboard/DashboardRow";
import { Panel } from "../components/dashboard/Panel";
import { StatPanel } from "../components/dashboard/StatPanel";
import { formatDaysLabel, TimeRangePicker } from "../components/dashboard/TimeRangePicker";
import { TimeSeriesPanel } from "../components/dashboard/TimeSeriesPanel";
import { ProviderQuotaCard } from "../components/ProviderQuotaCard";
import { SessionAskCard } from "../components/SessionAskCard";
import { TargetsTable } from "../components/TargetsTable";
import { useAnswerSessionAsk, useSessionAsks } from "../hooks/queries";
import { fixed } from "../lib/format";
import { formatReasoning, type JobStateTone, jobStateTone, normalizePathCompare } from "../lib/jobs";
import { elapsedMs, formatDurationCompact, formatRelativeFromServer, isNearTimeout, serverClockOffsetMs, timeLeftMs } from "../lib/overview";
import { buildChartSeries, type ChartSeriesData, extractCacheHitRatios, extractTokenTotals } from "../lib/series";
import { jobPath } from "../router";

/** A request to scroll to a section id; a new `seq` asks for a new scroll. */
export type OverviewAnchor = { id: string; seq: number };

export type OverviewViewProps = {
  overview: Overview | null;
  overviewFetchedAt?: number;
  overviewLoading: boolean;
  overviewError: string | null;
  targets: TargetsResponse | null;
  targetsLoading: boolean;
  targetsError: string | null;
  stats: StatsResponse | null;
  statsLoading: boolean;
  statsError: string | null;
  days: StatsDays;
  onDaysChange: (days: StatsDays) => void;
  quotas?: Quotas | null;
  quotasLoading?: boolean;
  quotasError?: string | null;
  quotasRefreshing?: boolean;
  onRefreshQuotas?: () => void;
  /** Removes a Coordinator progress snapshot on the server. */
  onCloseProgress?: (snapshot: CoordinatorProgress) => Promise<unknown>;
  onNavigate: (path: string) => void;
  anchor?: OverviewAnchor | null;
  nowMs?: number;
  /** Replaces the session ask loader and the answer call, for tests. */
  loadSessionAsks?: (signal?: AbortSignal) => Promise<SessionAsks>;
  answerSessionAsk?: typeof AnswerSessionAsk;
};

type TileTone = "neutral" | "warning" | "error";

type TileSpec = {
  title: string;
  label: string;
  value: string;
  unit?: string;
  detail: string;
  href: string;
  tone: TileTone;
};

const TICK_MS = 1000;
const TARGETS_ANCHOR = "#targets";
const NEEDS_ATTENTION_ANCHOR = "#needs-attention-heading";
const percent = (ratio: number) => `${fixed(ratio * 100, 1)}%`;
const count = (value: number) => value.toLocaleString();

/** Current client time, ticking once per second only while active jobs or unfinished Coordinator runs exist and the tab is visible. */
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

function buildHealthTile(overview: Overview | null, targets: TargetsResponse | null, overviewError: string | null, targetsError: string | null): TileSpec {
  if (!targets && !overview) {
    const err = targetsError ?? overviewError;
    return {
      title: "Health",
      label: err ? "Unavailable" : "Loading…",
      value: err ? "!" : "-",
      detail: err ?? "Checking targets and failures",
      href: TARGETS_ANCHOR,
      tone: err ? "error" : "neutral",
    };
  }

  const configInvalid = targets !== null && !targets.config.valid;
  const targetList = targets?.targets ?? [];
  const unhealthyTargets = targetList.filter((t) => !t.healthy || t.breaker_state === "open");
  const recentFailures = overview?.recent_failures.count ?? 0;

  if (configInvalid) {
    const issueCount = 1 + unhealthyTargets.length + recentFailures;
    return {
      title: "Health",
      label: "Config not valid",
      value: count(issueCount),
      unit: issueCount === 1 ? "issue" : "issues",
      detail: `${unhealthyTargets.length} unhealthy · ${recentFailures} failed (24h)`,
      href: TARGETS_ANCHOR,
      tone: "error",
    };
  }

  if (unhealthyTargets.length > 0 && recentFailures > 0) {
    const totalIssues = unhealthyTargets.length + recentFailures;
    return {
      title: "Health",
      label: "Degraded",
      value: count(totalIssues),
      unit: "issues",
      detail: `${unhealthyTargets.length} unhealthy · ${recentFailures} failed (24h)`,
      href: "/dashboard/jobs?state=failed",
      tone: "error",
    };
  }

  if (unhealthyTargets.length > 0) {
    return {
      title: "Health",
      label: "Unhealthy targets",
      value: count(unhealthyTargets.length),
      unit: unhealthyTargets.length === 1 ? "target" : "targets",
      detail: `${unhealthyTargets.length} of ${targetList.length} unhealthy · 0 failed (24h)`,
      href: TARGETS_ANCHOR,
      tone: "error",
    };
  }

  if (recentFailures > 0) {
    const targetNote = targets ? `${targetList.length}/${targetList.length} targets healthy` : targetsError ? "targets unavailable" : "checking targets";
    return {
      title: "Health",
      label: "Recent failures",
      value: count(recentFailures),
      unit: recentFailures === 1 ? "failure" : "failures",
      detail: `${recentFailures} failed (24h) · ${targetNote}`,
      href: "/dashboard/jobs?state=failed",
      tone: "error",
    };
  }

  if (!targets) {
    return {
      title: "Health",
      label: targetsError ? "Unavailable" : "Checking",
      value: "-",
      detail: `${targetsError ? "Targets unavailable" : "Checking targets"} · 0 failed (24h)`,
      href: TARGETS_ANCHOR,
      tone: "neutral",
    };
  }

  return {
    title: "Health",
    label: "Healthy",
    value: "0",
    unit: "issues",
    detail: `${targetList.length}/${targetList.length} targets healthy · 0 failed (24h)`,
    href: TARGETS_ANCHOR,
    tone: "neutral",
  };
}

function buildNeedsYouTile(
  overview: Overview | null,
  questionJobs: OverviewActiveJob[],
  nearTimeoutJobs: OverviewActiveJob[],
  sessionAskCount: number,
  overviewError: string | null,
): TileSpec {
  if (!overview) {
    return {
      title: "Needs you",
      label: overviewError ? "Unavailable" : "Loading…",
      value: "-",
      detail: overviewError ?? "Checking active jobs",
      href: "/dashboard/jobs?state=running",
      tone: "neutral",
    };
  }

  const uniqueJobIds = new Set([...questionJobs.map((j) => j.id), ...nearTimeoutJobs.map((j) => j.id)]);
  const total = uniqueJobIds.size + sessionAskCount;
  const questionTotal = questionJobs.length + sessionAskCount;
  const questionLabel = questionTotal === 1 ? "question" : "questions";
  const detail = `${questionTotal} ${questionLabel} · ${nearTimeoutJobs.length} near timeout`;

  if (total > 0) {
    const firstJob = questionJobs[0] ?? nearTimeoutJobs[0];
    return {
      title: "Needs you",
      label: "Action needed",
      value: count(total),
      detail,
      href: firstJob ? jobPath(firstJob.id) : NEEDS_ATTENTION_ANCHOR,
      tone: "warning",
    };
  }

  return {
    title: "Needs you",
    label: "Clear",
    value: "0",
    detail,
    href: "/dashboard/jobs?state=running",
    tone: "neutral",
  };
}

function buildRunningTile(overview: Overview | null, overviewError: string | null): TileSpec {
  if (!overview) {
    return {
      title: "Running",
      label: overviewError ? "Unavailable" : "Loading…",
      value: "-",
      detail: overviewError ?? "Checking queue",
      href: "/dashboard/jobs?state=running",
      tone: "neutral",
    };
  }

  const { running, queued } = overview.counts;
  return {
    title: "Running",
    label: running > 0 ? "Active" : queued > 0 ? "Queued" : "Idle",
    value: count(running),
    detail: `${count(queued)} queued`,
    href: running === 0 && queued > 0 ? "/dashboard/jobs?state=queued" : "/dashboard/jobs?state=running",
    tone: "neutral",
  };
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
        <h3 id="now-running-heading" className="text-lg font-semibold tracking-tight">
          Now running
        </h3>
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

  return (
    <section aria-labelledby="needs-attention-heading" className="flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card">
      <div className="flex items-center justify-between gap-2">
        <h3 id="needs-attention-heading" className="text-lg font-semibold tracking-tight">
          Needs attention
        </h3>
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
        <ul className="flex flex-col gap-2">
          {missingAnsweredAsks.map((id) => (
            <li key={`answered-session-ask-${id}`} role="status" className="rounded-md bg-warning-surface p-3 text-sm font-medium text-foreground ring-1 ring-warning/25">
              Answered elsewhere
            </li>
          ))}
          {sessionAsks.map((ask) => (
            <li key={`session-ask-${ask.id}`}>
              <SessionAskCard
                ask={ask}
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
          ))}
          {questionJobs.map((job) => {
            const href = jobPath(job.id);
            return (
              <li key={`question-${job.id}`}>
                <a
                  href={href}
                  onClick={(e) => handleLinkClick(e, href, onNavigate)}
                  className="flex flex-col gap-1 rounded-md bg-warning-surface p-3 text-sm text-warning-foreground ring-1 ring-warning/25 hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-semibold uppercase tracking-wide">Pending question</span>{" "}
                    <span className="truncate font-mono text-xs opacity-85">{job.agent || job.id}</span>
                  </div>
                  <p className="line-clamp-2 font-medium text-foreground">{job.pending_question?.text}</p>
                </a>
              </li>
            );
          })}
          {nearTimeoutJobs.map((job) => {
            const href = jobPath(job.id);
            const left = formatDurationCompact(timeLeftMs(job.deadline_at, nowMs, offsetMs));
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
          })}
          {failureJobs.map((job) => {
            const href = jobPath(job.id);
            const rel = formatRelativeFromServer(job.finished_at, nowMs, offsetMs);
            return (
              <li key={`failure-${job.id}`}>
                <a
                  href={href}
                  onClick={(e) => handleLinkClick(e, href, onNavigate)}
                  className="flex items-center justify-between gap-2 rounded-md bg-error-surface p-3 text-sm text-error-foreground ring-1 ring-destructive/20 hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100"
                >
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium text-foreground">{job.agent || "job"}</span>
                      {job.failure_kind && (
                        <>
                          {" "}
                          <span className="rounded bg-destructive/12 px-1.5 py-0.5 text-xs font-medium">{job.failure_kind}</span>
                        </>
                      )}
                    </div>
                    <div className="truncate text-xs text-muted-foreground">
                      <span className="font-mono">{job.id}</span>
                      {job.target ? ` · ${job.target}` : ""}
                    </div>
                  </div>
                  <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{rel}</span>
                </a>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

const JOB_STATE_ORDER = ["succeeded", "failed"] as const;
const JOB_STATE_LABELS = { succeeded: "Succeeded", failed: "Failed" };
const JOB_STATE_COLORS = { succeeded: "var(--color-success)", failed: "var(--color-destructive)" };
const ATTEMPT_REASON_LABELS = { initial: "Initial", retry: "Retry", fresh_session: "Fresh session", fallback: "Fallback", resume: "Resume" };
const TOKEN_CHART_NOTE = "Charts count tokens per attempt. The tables below count per job with the last attempt's model, so the two can differ after a failover.";
const DAY_SECONDS = 86_400;
const HOUR_SECONDS = 3_600;

type StatsCharts = {
  jobs: ChartSeriesData;
  successRate: ChartSeriesData;
  tokens: ChartSeriesData;
  cacheRatio: ChartSeriesData;
  attempts: ChartSeriesData;
  sessions: ChartSeriesData;
};

type StatsPanelState = {
  rangeLabel: string | null;
  error: string | null;
  loading: boolean;
};

const percentTick = (ratio: number) => `${Math.round(ratio * 100)}%`;

function buildStatsCharts(stats: StatsResponse | null): StatsCharts | null {
  if (!stats) return null;
  const buckets = stats.series ?? [];
  const bucketS = stats.bucket_s ?? (stats.days <= 1 ? HOUR_SECONDS : DAY_SECONDS);
  return {
    jobs: buildChartSeries({
      buckets,
      bucketS,
      extract: (b) => b.jobs_finished_by_state,
      missing: "zero",
      order: JOB_STATE_ORDER,
      labelMap: JOB_STATE_LABELS,
      colors: JOB_STATE_COLORS,
    }),
    successRate: buildChartSeries({ buckets, bucketS, extract: (b) => b.success_rate_by_target, missing: "gap" }),
    tokens: buildChartSeries({ buckets, bucketS, extract: extractTokenTotals, missing: "zero" }),
    cacheRatio: buildChartSeries({ buckets, bucketS, extract: extractCacheHitRatios, missing: "gap" }),
    attempts: buildChartSeries({
      buckets,
      bucketS,
      extract: (b) => b.attempts_by_reason,
      missing: "zero",
      order: Object.keys(ATTEMPT_REASON_LABELS),
      labelMap: ATTEMPT_REASON_LABELS,
    }),
    sessions: buildChartSeries({ buckets, bucketS, extract: (b) => b.new_sessions_by_target ?? {}, missing: "zero" }),
  };
}

/** In-page anchors keep the browser's own scroll behavior, so they get no `onNavigate`. */
function toStatPanelProps(spec: TileSpec, onNavigate: (path: string) => void) {
  const isAnchor = spec.href.startsWith("#");
  return {
    title: spec.title,
    badge: spec.label,
    value: spec.value,
    unit: spec.unit,
    detail: spec.detail,
    tone: spec.tone,
    href: spec.href,
    onNavigate: isAnchor ? undefined : onNavigate,
  };
}

function StatusStatPanels({ stats, panel }: { stats: StatsResponse | null; panel: StatsPanelState }) {
  const shared = { ...panel, hasData: stats !== null };
  const work = stats?.work_delegated;
  const succeeded = work?.by_state.succeeded ?? 0;
  const failed = work?.by_state.failed ?? 0;
  const hasFinishedOutcomes = succeeded + failed > 0;
  const totalJobs = work ? Object.values(work.by_state).reduce((sum, value) => sum + value, 0) : 0;
  const total = stats?.tokens.total;
  const hasTokenData = total !== undefined && total.input + total.cache_read > 0;
  const failoverSaves = stats ? stats.failover_saves.skipped_targets + stats.failover_saves.retries : 0;

  return (
    <>
      <StatPanel {...shared} title="Success rate" value={work && hasFinishedOutcomes ? percent(work.success_rate) : "No finished jobs"} muted={!hasFinishedOutcomes} />
      <StatPanel {...shared} title="Jobs finished" value={count(totalJobs)} detail={`${count(succeeded)} succeeded · ${count(failed)} failed`} />
      <StatPanel {...shared} title="Worker hours" value={fixed(work?.worker_hours ?? 0, 2)} unit="h" />
      <StatPanel {...shared} title="Cache hit ratio" value={total && hasTokenData ? percent(total.cache_hit_ratio) : "No token data"} muted={!hasTokenData} />
      <StatPanel {...shared} title="Failover saves" value={count(failoverSaves)} />
    </>
  );
}

function StatusRow({
  tiles,
  stats,
  panel,
  children,
  onNavigate,
}: {
  tiles: TileSpec[];
  stats: StatsResponse | null;
  panel: StatsPanelState;
  children: React.ReactNode;
  onNavigate: (path: string) => void;
}) {
  return (
    <DashboardRow id="status" title="Status">
      <div className="flex flex-col gap-4">
        <section aria-label="Status summary" className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
          {tiles.map((spec) => (
            <StatPanel key={spec.title} {...toStatPanelProps(spec, onNavigate)} />
          ))}
          <StatusStatPanels stats={stats} panel={panel} />
        </section>
        {children}
      </div>
    </DashboardRow>
  );
}

function JobsRow({ charts, panel }: { charts: StatsCharts | null; panel: StatsPanelState }) {
  return (
    <DashboardRow id="jobs" title="Jobs">
      <div className="grid grid-cols-1 gap-3 xl:grid-cols-2">
        <TimeSeriesPanel title="Jobs finished by state" variant="stacked-bar" data={charts?.jobs ?? null} {...panel} />
        <TimeSeriesPanel
          title="Success rate by target"
          variant="line"
          data={charts?.successRate ?? null}
          formatValue={percent}
          yTickFormatter={percentTick}
          yDomain={[0, 1]}
          {...panel}
        />
      </div>
    </DashboardRow>
  );
}

function TokensRow({ charts, panel }: { charts: StatsCharts | null; panel: StatsPanelState }) {
  return (
    <DashboardRow id="tokens" title="Tokens">
      <div className="grid grid-cols-1 gap-3 xl:grid-cols-2">
        <TimeSeriesPanel title="Tokens by model" description={TOKEN_CHART_NOTE} variant="stacked-area" data={charts?.tokens ?? null} {...panel} />
        <TimeSeriesPanel
          title="Cache hit ratio by model"
          description={TOKEN_CHART_NOTE}
          variant="line"
          data={charts?.cacheRatio ?? null}
          formatValue={percent}
          yTickFormatter={percentTick}
          yDomain={[0, 1]}
          {...panel}
        />
      </div>
    </DashboardRow>
  );
}

function plural(value: number, singular: string): string {
  return `${value} ${singular}${value === 1 ? "" : "s"}`;
}

function FailoverRow({ stats, charts, panel }: { stats: StatsResponse | null; charts: StatsCharts | null; panel: StatsPanelState }) {
  const shared = { ...panel, hasData: stats !== null };
  const saves = stats?.failover_saves;
  const unknown = saves
    ? [
        saves.unknown_skipped_targets > 0 && `${plural(saves.unknown_skipped_targets, "job")} (skipped targets)`,
        saves.unknown_attempts > 0 && `${plural(saves.unknown_attempts, "job")} (attempts)`,
      ].filter(Boolean)
    : [];
  return (
    <DashboardRow id="failover" title="Failover">
      <div className="flex flex-col gap-3">
        <TimeSeriesPanel title="Attempts by reason" variant="stacked-bar" data={charts?.attempts ?? null} {...panel} />
        <section aria-label="Failover saves by kind" className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <StatPanel {...shared} title="Jobs saved by skipping a target" value={count(saves?.skipped_targets ?? 0)} />
          <StatPanel {...shared} title="Jobs saved by a same-target retry" value={count(saves?.retries ?? 0)} />
        </section>
        {unknown.length > 0 && <p className="text-xs text-muted-foreground">Unknown for {unknown.join(" and ")}.</p>}
      </div>
    </DashboardRow>
  );
}

function SessionCountTable({ label, counts }: { label: string; counts: Readonly<Record<string, number>> }) {
  const entries = Object.entries(counts).sort(([aKey, a], [bKey, b]) => b - a || aKey.localeCompare(bKey));
  return (
    <div className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">{label}</h3>
      {entries.length === 0 ? (
        <p className="text-sm text-muted-foreground">No new worker sessions in this range.</p>
      ) : (
        <div className="overflow-x-auto">
          <table aria-label={label} className="w-full text-left text-sm">
            <thead className="text-muted-foreground">
              <tr>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Name
                </th>
                <th scope="col" className="py-2 text-right font-medium">
                  Sessions
                </th>
              </tr>
            </thead>
            <tbody>
              {entries.map(([key, value]) => (
                <tr key={key}>
                  <td className="py-1 pr-3">{key}</td>
                  <td className="py-1 text-right tabular-nums">{count(value)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

function SessionsRow({ stats, charts, panel }: { stats: StatsResponse | null; charts: StatsCharts | null; panel: StatsPanelState }) {
  const shared = { ...panel, hasData: stats !== null };
  const sessions = stats?.new_sessions;
  return (
    <DashboardRow id="sessions" title="Sessions">
      <div className="flex flex-col gap-3">
        <StatPanel {...shared} title="New worker sessions" value={sessions ? count(sessions.total) : "No session data"} muted={!sessions} />
        {sessions && sessions.unknown_attempts > 0 && (
          <p className="text-xs text-muted-foreground">Unknown for {plural(sessions.unknown_attempts, "attempt")} (recorded before schema 7).</p>
        )}
        <TimeSeriesPanel title="New worker sessions by target" variant="stacked-bar" data={charts?.sessions ?? null} {...panel} />
        <div className="grid grid-cols-1 gap-3 xl:grid-cols-2">
          <SessionCountTable label="New worker sessions by agent" counts={sessions?.by_agent ?? {}} />
          <SessionCountTable label="New worker sessions by project" counts={sessions?.by_project ?? {}} />
        </div>
      </div>
    </DashboardRow>
  );
}

function TargetsRow({ targets, loading, error }: { targets: TargetsResponse | null; loading: boolean; error: string | null }) {
  return (
    <div id="targets" className="scroll-mt-32 sm:scroll-mt-20">
      <DashboardRow id="targets" title="Targets">
        <TargetsTable targets={targets} loading={loading} error={error} />
      </DashboardRow>
    </div>
  );
}

function RefreshQuotasButton({ refreshing, error, onRefresh }: { refreshing: boolean; error: string | null; onRefresh?: () => void }) {
  const [announcement, setAnnouncement] = useState("");
  const wasRefreshing = useRef(false);
  useEffect(() => {
    if (refreshing) setAnnouncement("Refreshing quotas");
    else if (wasRefreshing.current) setAnnouncement(error ? "" : "Quotas refreshed");
    wasRefreshing.current = refreshing;
  }, [refreshing, error]);

  return (
    <>
      <Button
        variant="outline"
        size="sm"
        aria-label="Refresh quotas"
        aria-disabled={refreshing ? "true" : undefined}
        className="aria-disabled:cursor-not-allowed aria-disabled:opacity-50"
        onClick={() => {
          if (!refreshing) onRefresh?.();
        }}
      >
        <RefreshCw className={`size-3.5${refreshing ? " animate-spin motion-reduce:animate-none" : ""}`} aria-hidden="true" />
        Refresh
      </Button>
      <span className="sr-only" aria-live="polite">
        {announcement}
      </span>
    </>
  );
}

function QuotasRow({
  quotas,
  loading,
  error,
  refreshing,
  onRefresh,
  nowMs,
}: {
  quotas: Quotas | null;
  loading: boolean;
  error: string | null;
  refreshing: boolean;
  onRefresh?: () => void;
  nowMs: number;
}) {
  return (
    <div id="quotas" className="scroll-mt-32 sm:scroll-mt-20">
      <DashboardRow id="quotas" title="Quotas">
        <Panel
          title="Provider quotas"
          action={<RefreshQuotasButton refreshing={refreshing} error={error} onRefresh={onRefresh} />}
          error={quotas ? null : error}
          hasData={quotas !== null}
          loading={loading}
          loadingText="Loading quotas…"
        >
          {error && (
            <div role="status" className="callout callout-warning">
              Showing last loaded quotas. Refreshing failed: {error}
            </div>
          )}
          {quotas?.providers.length === 0 && <p className="text-sm text-muted-foreground">No quota providers configured.</p>}
          {quotas && quotas.providers.length > 0 && (
            <div className="grid gap-4 md:grid-cols-3">
              {quotas.providers.map((provider) => (
                <ProviderQuotaCard key={provider.id} provider={provider} now={nowMs} />
              ))}
            </div>
          )}
        </Panel>
      </DashboardRow>
    </div>
  );
}

/** Scrolls to the section that `anchor` names, once per `anchor.seq`, after the data above it has loaded. */
function useScrollToAnchor(anchor: OverviewAnchor | null, ready: boolean) {
  const doneSeq = useRef<number | null>(null);
  useEffect(() => {
    if (!anchor || !ready || doneSeq.current === anchor.seq) return;
    doneSeq.current = anchor.seq;
    document.getElementById(anchor.id)?.scrollIntoView({ block: "start" });
  }, [anchor, ready]);
}

export function OverviewView({
  overview,
  overviewFetchedAt,
  overviewLoading,
  overviewError,
  targets,
  targetsLoading,
  targetsError,
  stats,
  statsLoading,
  statsError,
  days,
  onDaysChange,
  quotas = null,
  quotasLoading = false,
  quotasError = null,
  quotasRefreshing = false,
  onRefreshQuotas,
  onCloseProgress,
  onNavigate,
  anchor = null,
  nowMs: overrideNowMs,
  loadSessionAsks,
  answerSessionAsk,
}: OverviewViewProps) {
  const sessionAsks = useSessionAsks({ load: loadSessionAsks }).data?.items ?? [];
  const { mutateAsync: answerAsk } = useAnswerSessionAsk({ answer: answerSessionAsk });
  useScrollToAnchor(anchor, !overviewLoading && !statsLoading && !targetsLoading);
  const hasActive = (overview?.active.length ?? 0) > 0;
  const hasLiveRun = overview?.coordinator_progress?.some((snapshot) => snapshot.finished_at === null) ?? false;
  const nowMs = useNow(hasActive || hasLiveRun, overrideNowMs);
  const offsetMs = overview ? serverClockOffsetMs(overview.now, overviewFetchedAt ?? nowMs) : 0;

  const active = overview?.active ?? [];
  const questionJobs = active.filter((job) => job.pending_question !== null);
  const nearTimeoutJobs = active.filter((job) => isNearTimeout(job, nowMs, offsetMs));

  const tiles: TileSpec[] = [
    buildHealthTile(overview, targets, overviewError, targetsError),
    buildNeedsYouTile(overview, questionJobs, nearTimeoutJobs, sessionAsks.length, overviewError),
    buildRunningTile(overview, overviewError),
  ];

  const charts = useMemo(() => buildStatsCharts(stats), [stats]);
  const panel: StatsPanelState = { rangeLabel: stats ? `Last ${formatDaysLabel(stats.days as StatsDays)}` : null, error: statsError, loading: statsLoading };
  const rangeLoading = stats !== null && stats.days !== days && !statsError;

  return (
    <main className="mx-auto flex max-w-[1600px] flex-col gap-6 p-4 sm:p-6">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-2xl font-semibold tracking-tight">Overview</h1>
        <div className="flex flex-wrap items-center gap-3">
          {rangeLoading && (
            <p role="status" aria-label="Stats range" className="text-xs text-muted-foreground">
              Loading {formatDaysLabel(days)}…
            </p>
          )}
          <TimeRangePicker value={days} onChange={onDaysChange} />
        </div>
      </header>

      <StatusRow tiles={tiles} stats={stats} panel={panel} onNavigate={onNavigate}>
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
      </StatusRow>

      <QuotasRow quotas={quotas} loading={quotasLoading} error={quotasError} refreshing={quotasRefreshing} onRefresh={onRefreshQuotas} nowMs={nowMs} />

      <JobsRow charts={charts} panel={panel} />
      <TokensRow charts={charts} panel={panel} />
      <FailoverRow stats={stats} charts={charts} panel={panel} />
      <SessionsRow stats={stats} charts={charts} panel={panel} />

      <TargetsRow targets={targets} loading={targetsLoading} error={targetsError} />
    </main>
  );
}
