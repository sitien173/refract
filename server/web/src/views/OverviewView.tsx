import { RefreshCw } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { CoordinatorProgress, Overview, OverviewActiveJob, Quotas, StatsDays, StatsResponse, TargetsResponse, TokenTotals } from "../api";
import { CoordinatorProgressCard } from "../components/CoordinatorProgressCard";
import { DashboardRow } from "../components/dashboard/DashboardRow";
import { Panel } from "../components/dashboard/Panel";
import { StatPanel } from "../components/dashboard/StatPanel";
import { formatDaysLabel, TimeRangePicker } from "../components/dashboard/TimeRangePicker";
import { TimeSeriesPanel } from "../components/dashboard/TimeSeriesPanel";
import { ProviderQuotaCard } from "../components/ProviderQuotaCard";
import { TargetsTable } from "../components/TargetsTable";
import { fixed } from "../lib/format";
import { formatReasoning, type JobStateTone, jobStateTone, pathFolderName, REMOVED_WORKTREES_GROUP } from "../lib/jobs";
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
  onNavigate: (path: string) => void;
  anchor?: OverviewAnchor | null;
  nowMs?: number;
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
const percent = (ratio: number) => `${fixed(ratio * 100, 1)}%`;
const count = (value: number) => value.toLocaleString();

/** Current client time, ticking once per second only while active jobs exist and the tab is visible. */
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

function buildNeedsYouTile(overview: Overview | null, questionJobs: OverviewActiveJob[], nearTimeoutJobs: OverviewActiveJob[], overviewError: string | null): TileSpec {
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
  const total = uniqueJobIds.size;
  const questionLabel = questionJobs.length === 1 ? "question" : "questions";
  const detail = `${questionJobs.length} ${questionLabel} · ${nearTimeoutJobs.length} near timeout`;

  if (total > 0) {
    const firstJob = questionJobs[0] ?? nearTimeoutJobs[0];
    return {
      title: "Needs you",
      label: "Action needed",
      value: count(total),
      detail,
      href: jobPath(firstJob.id),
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

function NowRunningCard({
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
  const active = overview?.active ?? [];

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
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading active jobs…
        </p>
      )}
      {hasData && active.length === 0 && <p className="text-sm text-muted-foreground">No jobs are running.</p>}
      {hasData && active.length > 0 && (
        <div className="overflow-x-auto">
          <table aria-label="Now running jobs" className="w-full text-left text-sm">
            <thead className="text-muted-foreground">
              <tr>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Job
                </th>
                <th scope="col" className="py-2 pr-3 font-medium">
                  State
                </th>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Agent
                </th>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Target
                </th>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Reasoning
                </th>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Elapsed
                </th>
                <th scope="col" className="py-2 pr-3 font-medium">
                  Steps
                </th>
                <th scope="col" className="py-2 font-medium">
                  Left
                </th>
              </tr>
            </thead>
            <tbody>
              {active.map((job) => {
                const href = jobPath(job.id);
                const tone = jobStateTone(job.state);
                const elapsed = formatDurationCompact(elapsedMs(job.started_at, nowMs, offsetMs));
                const hasTimeout = job.timeout_s > 0 && job.deadline_at !== null;
                const left = hasTimeout ? formatDurationCompact(timeLeftMs(job.deadline_at, nowMs, offsetMs)) : "-";
                const nearTimeout = isNearTimeout(job, nowMs, offsetMs);
                return (
                  <tr key={job.id} className="border-t border-border">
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
              })}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

function NeedsAttentionCard({
  overview,
  loading,
  error,
  questionJobs,
  nearTimeoutJobs,
  nowMs,
  offsetMs,
  onNavigate,
}: {
  overview: Overview | null;
  loading: boolean;
  error: string | null;
  questionJobs: OverviewActiveJob[];
  nearTimeoutJobs: OverviewActiveJob[];
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
}) {
  const hasData = overview !== null;
  const failuresCount = overview?.recent_failures.count ?? 0;
  const failureJobs = overview?.recent_failures.jobs ?? [];
  const isEmpty = hasData && questionJobs.length === 0 && nearTimeoutJobs.length === 0 && failuresCount === 0;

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
      {hasData && !isEmpty && (
        <ul className="flex flex-col gap-2">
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
  duration: ChartSeriesData;
  tokens: ChartSeriesData;
  cacheRatio: ChartSeriesData;
  attempts: ChartSeriesData;
};

type StatsPanelState = {
  rangeLabel: string | null;
  error: string | null;
  loading: boolean;
};

const percentTick = (ratio: number) => `${Math.round(ratio * 100)}%`;

function durationProjectLabels(keys: Iterable<string>): { labels: Record<string, string>; tooltips: Record<string, string> } {
  const labels: Record<string, string> = Object.create(null);
  const tooltips: Record<string, string> = Object.create(null);
  const byFolder = new Map<string, string[]>();
  for (const key of keys) {
    if (key === REMOVED_WORKTREES_GROUP) {
      labels[key] = key;
      continue;
    }
    tooltips[key] = key;
    const folder = pathFolderName(key) || key;
    const group = byFolder.get(folder) ?? [];
    group.push(key);
    byFolder.set(folder, group);
  }
  for (const [folder, group] of byFolder) {
    if (group.length === 1) {
      labels[group[0]] = folder;
      continue;
    }
    for (const key of group) {
      const segments = key.split(/[/\\]/).filter(Boolean);
      labels[key] = segments.length >= 2 ? `${segments[segments.length - 2]}/${segments[segments.length - 1]}` : key;
    }
  }
  return { labels, tooltips };
}

function buildStatsCharts(stats: StatsResponse | null): StatsCharts | null {
  if (!stats) return null;
  const buckets = stats.series ?? [];
  const bucketS = stats.bucket_s ?? (stats.days <= 1 ? HOUR_SECONDS : DAY_SECONDS);
  const projectKeys = new Set<string>();
  for (const bucket of buckets) {
    for (const key of Object.keys(bucket.mean_attempt_duration_ms_by_project)) {
      projectKeys.add(key);
    }
  }
  const { labels: durationLabels, tooltips: durationTooltips } = durationProjectLabels(projectKeys);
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
    duration: buildChartSeries({
      buckets,
      bucketS,
      extract: (b) => b.mean_attempt_duration_ms_by_project,
      missing: "gap",
      labelMap: durationLabels,
      tooltipMap: durationTooltips,
    }),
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

function CoordinatorProgressRow({ snapshots }: { snapshots: readonly CoordinatorProgress[] }) {
  if (snapshots.length === 0) return null;
  return (
    <DashboardRow id="coordinator-progress" title="Coordinator progress">
      <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
        {snapshots.map((snapshot) => (
          <CoordinatorProgressCard key={snapshot.repo_root} snapshot={snapshot} />
        ))}
      </div>
    </DashboardRow>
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

function BreakdownPanel({ stats, panel }: { stats: StatsResponse | null; panel: StatsPanelState }) {
  const breakdown = stats?.work_delegated.breakdown ?? [];
  const label = "Jobs by profile, agent, target, and state";
  return (
    <Panel title={label} {...panel} hasData={stats !== null}>
      {breakdown.length === 0 ? (
        <p className="py-4 text-center text-xs text-muted-foreground">No jobs finished in this window.</p>
      ) : (
        <div className="overflow-x-auto">
          <table aria-label={label} className="w-full border-collapse text-left text-xs">
            <thead className="text-muted-foreground">
              <tr>
                {["Profile", "Agent", "Target", "State", "Jobs"].map((heading) => (
                  <th key={heading} scope="col" className="py-1 pr-3 font-medium">
                    {heading}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {breakdown.map((row) => (
                <tr key={`${row.profile}/${row.agent}/${row.target}/${row.state}`} className="border-t border-border/60">
                  <td className="py-1 pr-3">{row.profile}</td>
                  <td className="py-1 pr-3">{row.agent}</td>
                  <td className="py-1 pr-3">{row.target}</td>
                  <td className="py-1 pr-3">{row.state}</td>
                  <td className="py-1 pr-3 tabular-nums">{count(row.jobs)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

function JobsRow({ stats, charts, panel }: { stats: StatsResponse | null; charts: StatsCharts | null; panel: StatsPanelState }) {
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
        <TimeSeriesPanel
          title="Mean attempt duration by project"
          variant="line"
          data={charts?.duration ?? null}
          formatValue={formatDurationCompact}
          yTickFormatter={formatDurationCompact}
          {...panel}
        />
        <BreakdownPanel stats={stats} panel={panel} />
      </div>
    </DashboardRow>
  );
}

function TokenTable({ title, rows }: { title: string; rows: Record<string, TokenTotals> }) {
  return (
    <div className="overflow-x-auto">
      <table aria-label={title} className="w-full border-collapse text-left text-xs">
        <thead className="text-muted-foreground">
          <tr>
            {["Name", "Jobs", "Uncached input", "Output", "Cache read", "Cache write", "Cache hit ratio"].map((heading) => (
              <th key={heading} scope="col" className="py-1 pr-3 font-medium">
                {heading}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {Object.entries(rows).map(([name, row]) => (
            <tr key={name} className="border-t border-border/60">
              <td className="py-1 pr-3">{name}</td>
              <td className="py-1 pr-3 tabular-nums">{count(row.jobs)}</td>
              <td className="py-1 pr-3 tabular-nums">{count(row.uncached_input)}</td>
              <td className="py-1 pr-3 tabular-nums">{count(row.output)}</td>
              <td className="py-1 pr-3 tabular-nums">{count(row.cache_read)}</td>
              <td className="py-1 pr-3 tabular-nums">{count(row.cache_write)}</td>
              <td className="py-1 pr-3 tabular-nums">{percent(row.cache_hit_ratio)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function TokenTablesPanel({ stats, panel }: { stats: StatsResponse | null; panel: StatsPanelState }) {
  const tokens = stats?.tokens;
  const empty = tokens !== undefined && Object.keys(tokens.by_model).length === 0 && Object.keys(tokens.by_backend).length === 0 && Object.keys(tokens.by_target).length === 0;
  return (
    <Panel
      title="Tokens by model, backend, and target"
      description="Tables count tokens per job with the last attempt's model."
      {...panel}
      hasData={stats !== null}
      className="xl:col-span-2"
    >
      {tokens &&
        (empty ? (
          <p className="py-4 text-center text-xs text-muted-foreground">No token usage in this window.</p>
        ) : (
          <div className="flex flex-col gap-4">
            <TokenTable title="Tokens by model" rows={tokens.by_model} />
            <TokenTable title="Tokens by backend" rows={tokens.by_backend} />
            <TokenTable title="Tokens by target" rows={tokens.by_target} />
          </div>
        ))}
    </Panel>
  );
}

function TokensRow({ stats, charts, panel }: { stats: StatsResponse | null; charts: StatsCharts | null; panel: StatsPanelState }) {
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
        <TokenTablesPanel stats={stats} panel={panel} />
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
  onNavigate,
  anchor = null,
  nowMs: overrideNowMs,
}: OverviewViewProps) {
  useScrollToAnchor(anchor, !overviewLoading && !statsLoading && !targetsLoading);
  const hasActive = (overview?.active.length ?? 0) > 0;
  const nowMs = useNow(hasActive, overrideNowMs);
  const offsetMs = overview ? serverClockOffsetMs(overview.now, overviewFetchedAt ?? nowMs) : 0;

  const active = overview?.active ?? [];
  const questionJobs = active.filter((job) => job.pending_question !== null);
  const nearTimeoutJobs = active.filter((job) => isNearTimeout(job, nowMs, offsetMs));

  const tiles: TileSpec[] = [
    buildHealthTile(overview, targets, overviewError, targetsError),
    buildNeedsYouTile(overview, questionJobs, nearTimeoutJobs, overviewError),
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
          <NowRunningCard overview={overview} loading={overviewLoading} error={overviewError} nowMs={nowMs} offsetMs={offsetMs} onNavigate={onNavigate} />
          <NeedsAttentionCard
            overview={overview}
            loading={overviewLoading}
            error={overviewError}
            questionJobs={questionJobs}
            nearTimeoutJobs={nearTimeoutJobs}
            nowMs={nowMs}
            offsetMs={offsetMs}
            onNavigate={onNavigate}
          />
        </div>
      </StatusRow>

      <CoordinatorProgressRow snapshots={overview?.coordinator_progress ?? []} />

      <JobsRow stats={stats} charts={charts} panel={panel} />
      <TokensRow stats={stats} charts={charts} panel={panel} />
      <FailoverRow stats={stats} charts={charts} panel={panel} />

      <TargetsRow targets={targets} loading={targetsLoading} error={targetsError} />
      <QuotasRow quotas={quotas} loading={quotasLoading} error={quotasError} refreshing={quotasRefreshing} onRefresh={onRefreshQuotas} nowMs={nowMs} />
    </main>
  );
}
