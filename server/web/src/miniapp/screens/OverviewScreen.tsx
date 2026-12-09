import { cn } from "@/lib/utils";
import type { Live, Overview } from "../../api";
import { StepsChecklist } from "../../components/StepsChecklist";
import { jobStateTone, pathFolderName, stateBadgeClass, stateDotClass } from "../../lib/jobs";
import { formatRelativeFromServer, serverClockOffsetMs } from "../../lib/overview";
import { ErrorBanner } from "../ErrorBanner";
import { formatMiniAppError } from "../errors";
import { miniAppJobPath, miniAppJobsPath } from "../router";

export type OverviewScreenProps = {
  overview: Overview | null;
  overviewFetchedAt?: number;
  overviewLoading: boolean;
  overviewError: unknown;
  live: Live | null;
  liveLoading: boolean;
  liveError: unknown;
  onNavigate: (path: string) => void;
  nowMs?: number;
};

const MAX_OUTPUT_LINES = 3;

function handleLinkClick(event: React.MouseEvent<HTMLAnchorElement>, href: string, onNavigate: (path: string) => void) {
  if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
  event.preventDefault();
  onNavigate(href);
}

function CountTile({
  label,
  value,
  href,
  tone = "neutral",
  onNavigate,
}: {
  label: string;
  value: string;
  href: string;
  tone?: "neutral" | "warning" | "error";
  onNavigate: (path: string) => void;
}) {
  const toneClass =
    tone === "error"
      ? "bg-error-surface text-error-foreground ring-1 ring-destructive/25"
      : tone === "warning"
        ? "bg-warning-surface text-warning-foreground ring-1 ring-warning/25"
        : "bg-card text-card-foreground";

  return (
    <a
      href={href}
      onClick={(event) => handleLinkClick(event, href, onNavigate)}
      className={cn("flex flex-col gap-1 rounded-lg p-3 shadow-card select-none active:scale-[0.98] motion-reduce:active:scale-100", toneClass)}
    >
      <span className="text-xs font-medium opacity-80">{label}</span>
      <span className="text-2xl font-semibold tracking-tight tabular-nums">{value}</span>
    </a>
  );
}

export function OverviewScreen({ overview, overviewFetchedAt, overviewLoading, overviewError, live, liveLoading, liveError, onNavigate, nowMs }: OverviewScreenProps) {
  const currentNowMs = nowMs ?? Date.now();
  const offsetMs = overview ? serverClockOffsetMs(overview.now, overviewFetchedAt ?? currentNowMs) : 0;

  const runningCount = live?.counts.running ?? overview?.counts.running ?? null;
  const queuedCount = live?.counts.queued ?? overview?.counts.queued ?? null;
  const questionJobs = overview ? overview.active.filter((job) => job.pending_question !== null) : [];
  const failureJobs = overview?.recent_failures.jobs ?? [];
  const failureCount = overview?.recent_failures.count ?? 0;

  const overviewErrText = overviewError ? formatMiniAppError(overviewError) : null;
  const liveErrText = liveError ? formatMiniAppError(liveError) : null;
  const showCombinedError = Boolean(overviewErrText && liveErrText && overviewErrText === liveErrText);

  const liveJobs = live?.jobs ?? [];
  const attentionEmpty = overview !== null && questionJobs.length === 0 && failureJobs.length === 0 && failureCount === 0;

  return (
    <div className="flex flex-col gap-4">
      {showCombinedError ? (
        <ErrorBanner error={overviewError} hasData={overview !== null || live !== null} />
      ) : (
        <>
          <ErrorBanner error={overviewError} hasData={overview !== null} />
          <ErrorBanner error={liveError} hasData={live !== null} />
        </>
      )}

      <section aria-label="Summary counts" className="grid grid-cols-2 gap-2.5">
        <CountTile label="Running" value={runningCount === null ? "-" : runningCount.toLocaleString()} href={miniAppJobsPath("running")} onNavigate={onNavigate} />
        <CountTile label="Queued" value={queuedCount === null ? "-" : queuedCount.toLocaleString()} href={miniAppJobsPath("queued")} onNavigate={onNavigate} />
        <CountTile
          label="Questions"
          value={overview ? questionJobs.length.toLocaleString() : "-"}
          href={questionJobs[0] ? miniAppJobPath(questionJobs[0].id) : miniAppJobsPath("running")}
          tone={questionJobs.length > 0 ? "warning" : "neutral"}
          onNavigate={onNavigate}
        />
        <CountTile
          label="Failed (24h)"
          value={overview ? failureCount.toLocaleString() : "-"}
          href={miniAppJobsPath("failed")}
          tone={failureCount > 0 ? "error" : "neutral"}
          onNavigate={onNavigate}
        />
      </section>

      <section aria-labelledby="miniapp-attention-heading" className="flex flex-col gap-2.5 rounded-lg bg-card p-4 shadow-card">
        <div className="flex items-center justify-between gap-2">
          <h2 id="miniapp-attention-heading" className="text-base font-semibold tracking-tight">
            Needs attention
          </h2>
          {failureCount > 0 && (
            <a
              href={miniAppJobsPath("failed")}
              onClick={(event) => handleLinkClick(event, miniAppJobsPath("failed"), onNavigate)}
              className="text-xs font-medium text-error-foreground hover:underline tabular-nums"
            >
              {failureCount.toLocaleString()} failed
            </a>
          )}
        </div>
        {overviewLoading && !overview && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading overview…
          </p>
        )}
        {attentionEmpty && <p className="text-sm text-muted-foreground">Nothing needs attention.</p>}
        {overview && !attentionEmpty && (
          <ul className="flex flex-col gap-2">
            {questionJobs.map((job) => {
              const href = miniAppJobPath(job.id);
              return (
                <li key={`question-${job.id}`}>
                  <a
                    href={href}
                    onClick={(event) => handleLinkClick(event, href, onNavigate)}
                    className="flex flex-col gap-1 rounded-md bg-warning-surface p-3 text-sm text-warning-foreground ring-1 ring-warning/25"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-semibold uppercase tracking-wide">Pending question</span>
                      <span className="truncate font-mono text-xs opacity-85">{job.agent || job.id}</span>
                    </div>
                    <p className="font-medium text-foreground break-words">{job.pending_question?.text}</p>
                  </a>
                </li>
              );
            })}
            {failureJobs.map((job) => {
              const href = miniAppJobPath(job.id);
              const rel = formatRelativeFromServer(job.finished_at, currentNowMs, offsetMs);
              return (
                <li key={`failure-${job.id}`}>
                  <a
                    href={href}
                    onClick={(event) => handleLinkClick(event, href, onNavigate)}
                    className="flex items-center justify-between gap-2 rounded-md bg-error-surface p-3 text-sm text-error-foreground ring-1 ring-destructive/20"
                  >
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="font-medium text-foreground">{job.agent || "job"}</span>
                        {job.failure_kind && <span className="rounded bg-destructive/12 px-1.5 py-0.5 text-xs font-medium">{job.failure_kind}</span>}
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

      <section aria-labelledby="miniapp-running-heading" className="flex flex-col gap-3 rounded-lg bg-card p-4 shadow-card">
        <div className="flex items-center justify-between gap-2">
          <h2 id="miniapp-running-heading" className="text-base font-semibold tracking-tight">
            Running workers
          </h2>
          <a
            href={miniAppJobsPath("running")}
            onClick={(event) => handleLinkClick(event, miniAppJobsPath("running"), onNavigate)}
            className="text-xs font-medium text-primary hover:underline"
          >
            All jobs
          </a>
        </div>
        {liveLoading && !live && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading running workers…
          </p>
        )}
        {live && liveJobs.length === 0 && <p className="text-sm text-muted-foreground">No workers are running.</p>}
        {live && liveJobs.length > 0 && (
          <ul className="flex flex-col gap-3">
            {liveJobs.map((job) => {
              const href = miniAppJobPath(job.id);
              const tone = jobStateTone(job.state);
              const recentLines = job.latest.slice(-MAX_OUTPUT_LINES);
              const metaParts = [job.target, job.model, job.project_root ? pathFolderName(job.project_root) : null].filter(Boolean);
              return (
                <li key={job.id} className="flex flex-col gap-2 rounded-md border border-border bg-background/40 p-3">
                  <a href={href} onClick={(event) => handleLinkClick(event, href, onNavigate)} className="flex flex-col gap-1">
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-sm font-semibold text-foreground">{job.agent || "job"}</span>
                      <div className="flex shrink-0 items-center gap-1.5">
                        {job.pending_question && <span className="rounded-full bg-warning-surface px-2 py-0.5 text-[11px] font-medium text-warning-foreground">Question</span>}
                        <span className={cn("inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs font-medium", stateBadgeClass(tone))}>
                          <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateDotClass(tone))} />
                          <span>{job.state}</span>
                        </span>
                      </div>
                    </div>
                    <div className="truncate text-xs text-muted-foreground">
                      <span className="font-mono">{job.id.slice(0, 8)}</span>
                      {metaParts.length > 0 ? ` · ${metaParts.join(" · ")}` : ""}
                    </div>
                  </a>

                  {job.steps && job.steps.length > 0 && <StepsChecklist steps={job.steps} />}

                  <section aria-label={`Recent output for ${job.id}`} className="rounded-md bg-muted/60 p-2 font-mono text-xs text-foreground">
                    {recentLines.length === 0 ? (
                      <p className="font-sans text-xs text-muted-foreground">No recent output yet.</p>
                    ) : (
                      <ul className="flex flex-col gap-1">
                        {recentLines.map((line) => (
                          <li key={line.seq} className="flex items-baseline gap-1.5 break-words">
                            {line.kind && <span className="shrink-0 text-[10px] uppercase text-muted-foreground">{line.kind}</span>}
                            <span className="min-w-0 break-words">{line.text}</span>
                          </li>
                        ))}
                      </ul>
                    )}
                  </section>
                </li>
              );
            })}
          </ul>
        )}
      </section>
    </div>
  );
}
