import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { JobPage, JobSummary } from "../../api";
import { jobFailureKind, jobLabel, jobStateTone, pathFolderName, stateBadgeClass, stateDotClass } from "../../lib/jobs";
import { ErrorBanner } from "../ErrorBanner";
import { miniAppJobPath } from "../router";

export type JobsScreenProps = {
  jobs: JobSummary[];
  options: JobPage["options"];
  stateFilter: string;
  loading: boolean;
  error: unknown;
  nextCursor: string | null;
  loadingMore: boolean;
  loadMoreError: string | null;
  onStateChange: (state: string) => void;
  onLoadMore: () => void;
  onSelectJob: (id: string) => void;
};

const DEFAULT_STATES = ["running", "queued", "failed", "succeeded", "cancelled", "interrupted"] as const;

function buildStateOptions(optionStates: readonly string[], currentState: string): string[] {
  const seen = new Set<string>();
  const ordered: string[] = [];
  for (const state of [...DEFAULT_STATES, ...optionStates, ...(currentState ? [currentState] : [])]) {
    if (state && !seen.has(state)) {
      seen.add(state);
      ordered.push(state);
    }
  }
  return ordered;
}

function formatStateLabel(state: string): string {
  return state ? state[0].toUpperCase() + state.slice(1) : "All";
}

export function JobsScreen({ jobs, options, stateFilter, loading, error, nextCursor, loadingMore, loadMoreError, onStateChange, onLoadMore, onSelectJob }: JobsScreenProps) {
  const states = buildStateOptions(options.states, stateFilter);

  return (
    <div className="flex flex-col gap-3">
      <fieldset className="flex items-center gap-1.5 overflow-x-auto pb-1">
        <legend className="sr-only">Filter jobs by state</legend>
        <Button size="sm" variant={stateFilter === "" ? "default" : "secondary"} aria-pressed={stateFilter === ""} onClick={() => onStateChange("")}>
          All
        </Button>
        {states.map((state) => (
          <Button key={state} size="sm" variant={stateFilter === state ? "default" : "secondary"} aria-pressed={stateFilter === state} onClick={() => onStateChange(state)}>
            {formatStateLabel(state)}
          </Button>
        ))}
      </fieldset>

      <ErrorBanner error={error} hasData={jobs.length > 0} />

      {loading && jobs.length === 0 && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading jobs…
        </p>
      )}

      {!loading && !error && jobs.length === 0 && (
        <div className="rounded-lg bg-card p-6 text-center text-sm text-muted-foreground shadow-card">{stateFilter ? `No ${stateFilter} jobs found.` : "No jobs found."}</div>
      )}

      {jobs.length > 0 && (
        <ul aria-label="Jobs" className="flex flex-col gap-2">
          {jobs.map((job) => {
            const href = miniAppJobPath(job.id);
            const tone = jobStateTone(job.state);
            const label = jobLabel(job);
            const failureKind = jobFailureKind(job);
            const folder = job.project_root ? pathFolderName(job.project_root) : null;

            return (
              <li key={job.id}>
                <a
                  href={href}
                  onClick={(event) => {
                    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
                    event.preventDefault();
                    onSelectJob(job.id);
                  }}
                  className="flex flex-col gap-1.5 rounded-lg bg-card p-3.5 shadow-card active:scale-[0.99] motion-reduce:active:scale-100"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="truncate text-sm font-semibold text-foreground">{label.title}</span>
                    <span className={cn("inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-xs font-medium", stateBadgeClass(tone))}>
                      <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateDotClass(tone))} />
                      <span>{job.state}</span>
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                    {folder && <span className="truncate font-medium text-foreground/80">{folder}</span>}
                    {folder && label.meta && <span aria-hidden="true">·</span>}
                    <span className="truncate">{label.meta}</span>
                    {failureKind && <span className="rounded bg-error-surface px-1.5 py-0.5 font-medium text-error-foreground">{failureKind}</span>}
                  </div>
                </a>
              </li>
            );
          })}
        </ul>
      )}

      {loadMoreError && (
        <div role="alert" className="callout callout-error">
          {loadMoreError}
        </div>
      )}

      {nextCursor && (
        <Button variant="secondary" className="w-full" disabled={loadingMore} onClick={onLoadMore}>
          {loadingMore ? "Loading…" : "Load more"}
        </Button>
      )}
    </div>
  );
}
