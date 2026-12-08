import { useEffect, useState } from "react";
import { cn } from "@/lib/utils";
import type { Overview, OverviewActiveJob, Quotas, StatsResponse, TargetsResponse, TargetView } from "../api";
import { DailyChart, fillDays, fixed } from "../components/DailyChart";
import { type JobStateTone, jobStateTone } from "../lib/jobs";
import { elapsedMs, formatDurationCompact, formatRelativeFromServer, isNearTimeout, serverClockOffsetMs, timeLeftMs } from "../lib/overview";
import { jobPath } from "../router";
import { ProviderCard } from "./UsageView";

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
  quotas?: Quotas | null;
  quotasLoading?: boolean;
  quotasError?: string | null;
  onNavigate: (path: string) => void;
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

type BackendGroup = {
  backend: string;
  targets: TargetView[];
  healthyCount: number;
  attentionRank: number;
};

const TICK_MS = 1000;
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

function tileToneClass(tone: TileTone): string {
  switch (tone) {
    case "error":
      return "bg-error-surface text-error-foreground ring-1 ring-destructive/30";
    case "warning":
      return "bg-warning-surface text-warning-foreground ring-1 ring-warning/30";
    default:
      return "bg-card text-card-foreground";
  }
}

function tileBadgeClass(tone: TileTone): string {
  switch (tone) {
    case "error":
      return "bg-destructive/12 text-error-foreground";
    case "warning":
      return "bg-warning/15 text-warning-foreground";
    default:
      return "bg-muted text-muted-foreground";
  }
}

function tileDotClass(tone: TileTone): string {
  switch (tone) {
    case "error":
      return "bg-destructive";
    case "warning":
      return "bg-warning";
    default:
      return "bg-muted-foreground";
  }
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

function targetAttentionRank(target: TargetView): number {
  if (!target.healthy || target.breaker_state === "open") return 0;
  if (target.breaker_state !== "closed") return 1;
  return 2;
}

function groupTargetsByBackend(targets: readonly TargetView[]): BackendGroup[] {
  const map = new Map<string, BackendGroup>();
  for (const target of targets) {
    let group = map.get(target.backend);
    if (!group) {
      group = { backend: target.backend, targets: [], healthyCount: 0, attentionRank: 2 };
      map.set(target.backend, group);
    }
    group.targets.push(target);
    if (target.healthy) group.healthyCount += 1;
    group.attentionRank = Math.min(group.attentionRank, targetAttentionRank(target));
  }
  for (const group of map.values()) {
    group.targets.sort((a, b) => targetAttentionRank(a) - targetAttentionRank(b) || a.id.localeCompare(b.id));
  }
  return [...map.values()].sort((a, b) => a.attentionRank - b.attentionRank || a.backend.localeCompare(b.backend));
}

function buildHealthTile(overview: Overview | null, targets: TargetsResponse | null, overviewError: string | null, targetsError: string | null): TileSpec {
  if (!targets && !overview) {
    const err = targetsError ?? overviewError;
    return {
      title: "Health",
      label: err ? "Unavailable" : "Loading…",
      value: err ? "!" : "-",
      detail: err ?? "Checking targets and failures",
      href: "/dashboard/targets",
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
      href: "/dashboard/targets",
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
      href: "/dashboard/targets",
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
      href: "/dashboard/targets",
      tone: "neutral",
    };
  }

  return {
    title: "Health",
    label: "Healthy",
    value: "0",
    unit: "issues",
    detail: `${targetList.length}/${targetList.length} targets healthy · 0 failed (24h)`,
    href: "/dashboard/targets",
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

function buildUsageTile(stats: StatsResponse | null, statsError: string | null): TileSpec {
  if (!stats) {
    return {
      title: "Last 7 days",
      label: statsError ? "Unavailable" : "Loading…",
      value: "-",
      detail: statsError ?? "Loading 7-day usage",
      href: "/dashboard/insights?days=7",
      tone: "neutral",
    };
  }

  const totalJobs = Object.values(stats.work_delegated.by_state).reduce((sum, value) => sum + value, 0);
  const succeeded = stats.work_delegated.by_state.succeeded ?? 0;
  const failed = stats.work_delegated.by_state.failed ?? 0;
  const hasFinishedOutcomes = succeeded + failed > 0;
  const hasTokenData = stats.tokens.total.input + stats.tokens.total.cache_read > 0;

  return {
    title: "Last 7 days",
    label: hasFinishedOutcomes ? `${percent(stats.work_delegated.success_rate)} pass` : "No finished jobs",
    value: count(totalJobs),
    unit: totalJobs === 1 ? "job" : "jobs",
    detail: `${fixed(stats.work_delegated.worker_hours, 2)} h · ${hasTokenData ? `${percent(stats.tokens.total.cache_hit_ratio)} cache` : "No token data"}`,
    href: "/dashboard/insights?days=7",
    tone: "neutral",
  };
}

function SummaryTile({ spec, onNavigate }: { spec: TileSpec; onNavigate: (path: string) => void }) {
  return (
    <a
      href={spec.href}
      data-tone={spec.tone}
      onClick={(e) => handleLinkClick(e, spec.href, onNavigate)}
      className={cn(
        "flex flex-col justify-between gap-3 rounded-lg p-4 shadow-card select-none hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100",
        tileToneClass(spec.tone),
      )}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="text-sm font-medium">{spec.title}</span>{" "}
        <span className={cn("inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-xs font-medium", tileBadgeClass(spec.tone))}>
          {spec.tone !== "neutral" && <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", tileDotClass(spec.tone))} />}
          <span>{spec.label}</span>
        </span>
      </div>
      <div className="flex items-baseline gap-1.5">
        <span className="text-3xl font-semibold tracking-tight tabular-nums">{spec.value}</span>
        {spec.unit && (
          <>
            {" "}
            <span className="text-sm opacity-80">{spec.unit}</span>
          </>
        )}
      </div>
      <div className={cn("text-xs tabular-nums", spec.tone === "neutral" ? "text-muted-foreground" : "opacity-90")}>{spec.detail}</div>
    </a>
  );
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
                    <div className="flex items-center gap-2">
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

function TargetsSummaryCard({
  targets,
  loading,
  error,
  onNavigate,
}: {
  targets: TargetsResponse | null;
  loading: boolean;
  error: string | null;
  onNavigate: (path: string) => void;
}) {
  const hasData = targets !== null;
  const list = targets?.targets ?? [];
  const config = targets?.config ?? null;
  const groups = groupTargetsByBackend(list);

  return (
    <section aria-labelledby="targets-summary-heading" className="flex flex-col gap-4 rounded-lg bg-card p-5 shadow-card">
      <div className="flex items-center justify-between gap-2">
        <h2 id="targets-summary-heading" className="text-lg font-semibold tracking-tight">
          Targets
        </h2>
        <a
          href="/dashboard/targets"
          onClick={(e) => handleLinkClick(e, "/dashboard/targets", onNavigate)}
          className="text-xs font-medium text-primary hover:underline active:scale-[0.97] motion-reduce:active:scale-100"
        >
          View all targets
        </a>
      </div>
      <CardError error={error} hasData={hasData} />
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading targets…
        </p>
      )}
      {hasData && config && !config.valid && (
        <div className="callout callout-error" role="alert">
          <p className="font-semibold">Config not valid</p>
          <p>{config.latest_error || "Configuration is not loaded."}</p>
        </div>
      )}
      {hasData && list.length === 0 && <p className="text-sm text-muted-foreground">No targets configured.</p>}
      {hasData && list.length > 0 && (
        <div className="flex flex-col gap-4">
          {groups.map((group) => {
            const countText = group.targets.length === 1 ? "1 target" : `${group.targets.length} targets`;
            return (
              <div key={group.backend} className="flex flex-col gap-2">
                <h3 className="text-sm font-semibold tracking-tight text-muted-foreground">
                  {group.backend} · {countText} · {group.healthyCount} healthy
                </h3>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
                  {group.targets.map((target) => {
                    const href = `/dashboard/jobs?target=${encodeURIComponent(target.id)}`;
                    const rank = targetAttentionRank(target);
                    const ringClass = rank === 0 ? "bg-error-surface/60 ring-1 ring-destructive/30" : rank === 1 ? "bg-warning-surface/60 ring-1 ring-warning/30" : "bg-muted/45";
                    const dotClass = rank === 0 ? "bg-destructive" : rank === 1 ? "bg-warning" : "bg-success";
                    const healthLabel = !target.healthy ? "Unhealthy" : target.breaker_state !== "closed" ? target.breaker_state.replaceAll("_", " ") : "Healthy";
                    return (
                      <a
                        key={target.id}
                        href={href}
                        onClick={(e) => handleLinkClick(e, href, onNavigate)}
                        className={cn(
                          "flex items-center justify-between gap-3 rounded-md px-3 py-2.5 text-sm hover:brightness-[0.985] active:scale-[0.97] motion-reduce:active:scale-100",
                          ringClass,
                        )}
                      >
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", dotClass)} />
                            <span className="truncate font-medium text-foreground">{target.id}</span>
                          </div>
                          <div className="truncate text-xs text-muted-foreground">
                            {target.model} · {healthLabel}
                          </div>
                        </div>
                        <span className="shrink-0 text-xs font-medium text-muted-foreground tabular-nums">
                          {target.active}/{target.max_concurrency}
                        </span>
                      </a>
                    );
                  })}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}

function QuotasCard({
  quotas,
  loading,
  error,
  nowMs,
  onNavigate,
}: {
  quotas: Quotas | null;
  loading: boolean;
  error: string | null;
  nowMs: number;
  onNavigate: (path: string) => void;
}) {
  return (
    <section aria-labelledby="quotas-heading" className="flex flex-col gap-4 rounded-lg bg-card p-5 shadow-card">
      <div className="flex items-center justify-between gap-2">
        <h2 id="quotas-heading" className="text-lg font-semibold tracking-tight">
          Provider quotas
        </h2>
        <a
          href="/dashboard/usage"
          onClick={(e) => handleLinkClick(e, "/dashboard/usage", onNavigate)}
          className="text-xs font-medium text-primary hover:underline active:scale-[0.97] motion-reduce:active:scale-100"
        >
          Open Usage
        </a>
      </div>
      {error && !quotas && <p className="callout callout-error text-sm">{error}</p>}
      {loading && !quotas && <p className="text-sm text-muted-foreground">Loading quotas…</p>}
      {quotas && quotas.providers.length === 0 && <p className="text-sm text-muted-foreground">No quota providers configured.</p>}
      {quotas && quotas.providers.length > 0 && (
        <div className="grid gap-4 md:grid-cols-3">
          {quotas.providers.map((provider) => (
            <ProviderCard key={provider.id} provider={provider} now={nowMs} />
          ))}
        </div>
      )}
    </section>
  );
}

function UsageCard({
  stats,
  loading,
  error,
  nowMs,
  offsetMs,
  onNavigate,
}: {
  stats: StatsResponse | null;
  loading: boolean;
  error: string | null;
  nowMs: number;
  offsetMs: number;
  onNavigate: (path: string) => void;
}) {
  const hasData = stats !== null;
  const succeeded = stats?.work_delegated.by_state.succeeded ?? 0;
  const failed = stats?.work_delegated.by_state.failed ?? 0;
  const hasFinishedOutcomes = succeeded + failed > 0;
  const hasTokenData = stats !== null && stats.tokens.total.input + stats.tokens.total.cache_read > 0;
  const totalTokens = stats ? stats.tokens.total.uncached_input + stats.tokens.total.cache_read + stats.tokens.total.cache_write + stats.tokens.total.output : 0;
  const failoverSaves = stats ? stats.failover_saves.skipped_targets + stats.failover_saves.retries : 0;
  const days = stats ? fillDays(stats.work_delegated.daily, 7, nowMs + offsetMs, -new Date().getTimezoneOffset() || 0) : [];

  return (
    <section aria-labelledby="usage-heading" className="flex flex-col gap-4 rounded-lg bg-card p-5 shadow-card">
      <div className="flex items-center justify-between gap-2">
        <h2 id="usage-heading" className="text-lg font-semibold tracking-tight">
          Usage, last 7 days
        </h2>
        <a
          href="/dashboard/insights?days=7"
          onClick={(e) => handleLinkClick(e, "/dashboard/insights?days=7", onNavigate)}
          className="text-xs font-medium text-primary hover:underline active:scale-[0.97] motion-reduce:active:scale-100"
        >
          View insights
        </a>
      </div>
      <CardError error={error} hasData={hasData} />
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading usage…
        </p>
      )}
      {stats && (
        <div className="grid grid-cols-1 gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,2fr)] lg:items-start">
          <dl aria-label="Last 7 days metrics" className="grid grid-cols-2 gap-3">
            <div className="flex flex-col gap-0.5 rounded-md bg-muted/45 p-3">
              <dt className="text-xs text-muted-foreground">Success rate</dt>
              <dd className={hasFinishedOutcomes ? "text-lg font-semibold tracking-tight tabular-nums" : "text-sm font-medium text-muted-foreground"}>
                {hasFinishedOutcomes ? percent(stats.work_delegated.success_rate) : "No finished jobs"}
              </dd>
            </div>
            <div className="flex flex-col gap-0.5 rounded-md bg-muted/45 p-3">
              <dt className="text-xs text-muted-foreground">Worker hours</dt>
              <dd className="text-lg font-semibold tracking-tight tabular-nums">{fixed(stats.work_delegated.worker_hours, 2)}</dd>
            </div>
            <div className="flex flex-col gap-0.5 rounded-md bg-muted/45 p-3">
              <dt className="text-xs text-muted-foreground">Tokens</dt>
              <dd className="text-lg font-semibold tracking-tight tabular-nums">{count(totalTokens)}</dd>
            </div>
            <div className="flex flex-col gap-0.5 rounded-md bg-muted/45 p-3">
              <dt className="text-xs text-muted-foreground">Cache hit ratio</dt>
              <dd className={hasTokenData ? "text-lg font-semibold tracking-tight tabular-nums" : "text-sm font-medium text-muted-foreground"}>
                {hasTokenData ? percent(stats.tokens.total.cache_hit_ratio) : "No token data"}
              </dd>
            </div>
            <div className="col-span-2 flex flex-col gap-0.5 rounded-md bg-muted/45 p-3 sm:col-span-1">
              <dt className="text-xs text-muted-foreground">Failover saves</dt>
              <dd className="text-lg font-semibold tracking-tight tabular-nums">{count(failoverSaves)}</dd>
            </div>
          </dl>
          <div className="min-w-0">
            <DailyChart days={days} windowDays={7} />
          </div>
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
  targets,
  targetsLoading,
  targetsError,
  stats,
  statsLoading,
  statsError,
  quotas = null,
  quotasLoading = false,
  quotasError = null,
  onNavigate,
  nowMs: overrideNowMs,
}: OverviewViewProps) {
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
    buildUsageTile(stats, statsError),
  ];

  return (
    <main className="mx-auto flex max-w-[1600px] flex-col gap-6 p-6">
      <header className="flex items-center justify-between">
        <h1 className="text-2xl font-semibold tracking-tight">Overview</h1>
      </header>

      <section aria-label="Status summary" className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
        {tiles.map((spec) => (
          <SummaryTile key={spec.title} spec={spec} onNavigate={onNavigate} />
        ))}
      </section>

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

      <TargetsSummaryCard targets={targets} loading={targetsLoading} error={targetsError} onNavigate={onNavigate} />

      {(quotas || quotasLoading || quotasError) && <QuotasCard quotas={quotas} loading={quotasLoading} error={quotasError} nowMs={nowMs} onNavigate={onNavigate} />}

      <UsageCard stats={stats} loading={statsLoading} error={statsError} nowMs={nowMs} offsetMs={offsetMs} onNavigate={onNavigate} />
    </main>
  );
}
