import { ChevronRight } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { JobSummary } from "../api";
import { groupJobsByRepo, jobFailureKind, jobLabel, jobStateTone, stateBadgeClass, stateDotClass, titleSuffixes } from "../lib/jobs";

type JobListProps = {
  jobs: JobSummary[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  loading?: boolean;
  error?: string | null;
};

type CollapsibleGroupProps = {
  defaultOpen: boolean;
  reveal: boolean;
  className: string;
  summary: ReactNode;
  children: ReactNode;
};

/** Uncontrolled `<details>` that opens on mount or when `reveal` turns true without fighting user toggles. */
function CollapsibleGroup({ defaultOpen, reveal, className, summary, children }: CollapsibleGroupProps) {
  const [initialOpen] = useState(() => defaultOpen || reveal);
  const detailsRef = useRef<HTMLDetailsElement>(null);

  useEffect(() => {
    if (reveal && detailsRef.current) {
      detailsRef.current.open = true;
    }
  }, [reveal]);

  return (
    <details ref={detailsRef} open={initialOpen} className={className}>
      {summary}
      {children}
    </details>
  );
}

export function JobList({ jobs, selectedId, onSelect, loading = false, error = null }: JobListProps) {
  const groups = groupJobsByRepo(jobs);
  const suffixes = titleSuffixes(jobs);

  const renderJobRow = (job: JobSummary) => {
    const { title, meta, time } = jobLabel(job);
    const suffix = suffixes.get(job.id);
    const isSelected = job.id === selectedId;
    const tone = jobStateTone(job.state);
    const failureKind = jobFailureKind(job);
    const succeeded = job.state === "succeeded";
    const muted = isSelected ? "text-background/80" : "text-muted-foreground";
    return (
      <Button
        key={job.id}
        className="relative h-[52px] w-full flex-col items-stretch justify-center gap-0 px-3 py-2 text-left"
        variant={isSelected ? "default" : "ghost"}
        data-job-id={job.id}
        aria-current={isSelected ? "page" : undefined}
        onClick={() => onSelect(job.id)}
      >
        <span className="flex min-w-0 items-center gap-2 leading-5">
          <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", stateDotClass(tone))} />
          <span title={suffix ? `${title} · ${suffix}` : title} className="min-w-0 truncate text-sm font-medium">
            {title}
          </span>
          {suffix && (
            <>
              {" "}
              <span className={cn("max-w-[60%] shrink-0 truncate text-xs font-normal", muted)}>· {suffix}</span>
            </>
          )}
          {succeeded && (
            <>
              {" "}
              <span className="sr-only">succeeded</span>
            </>
          )}{" "}
          <span className={cn("ml-auto shrink-0 text-xs font-normal tabular-nums", muted)}>{time}</span>
        </span>{" "}
        <span className="flex min-w-0 items-center gap-2 pl-4 text-xs leading-4">
          <span className={cn("min-w-0 truncate font-normal", muted)}>{meta}</span>
          {failureKind && (
            <>
              {" "}
              <span className={cn("shrink-0 font-medium", isSelected ? "text-background" : "text-destructive")}>{failureKind}</span>
            </>
          )}
          {!succeeded && (
            <>
              {" "}
              <span data-state-tone={tone} className={cn("ml-auto shrink-0 rounded-full px-2 text-xs font-medium", stateBadgeClass(tone, isSelected))}>
                {job.state}
              </span>
            </>
          )}
        </span>
      </Button>
    );
  };

  return (
    <nav aria-label="Jobs" className="flex flex-col gap-2">
      {error && (
        <div role="alert" className="callout callout-error">
          {error}
        </div>
      )}
      {loading && (
        <p role="status" className="px-1 text-sm text-muted-foreground">
          {jobs.length ? "Refreshing jobs…" : "Loading jobs…"}
        </p>
      )}
      {groups.map((group) => {
        const singleWorktree = !group.isRemovedSentinel && group.worktrees.length === 1;
        const repoOpen = !group.allRemoved && !group.isRemovedSentinel;
        const repoHasSelected = selectedId !== null && group.worktrees.some((wt) => wt.items.some((job) => job.id === selectedId));
        const showRepoRemoved = singleWorktree && group.allRemoved;
        return (
          <CollapsibleGroup
            key={group.root || "no-project"}
            defaultOpen={repoOpen}
            reveal={repoHasSelected}
            className="group/repo space-y-1"
            summary={
              <summary className="flex cursor-pointer select-none items-center gap-2 list-none px-1 py-1 text-xs font-semibold text-foreground [&::-webkit-details-marker]:hidden">
                <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground transition-transform group-open/repo:rotate-90" />
                <span title={group.name} className="min-w-0 truncate">
                  {group.name}
                </span>
                {group.root && !group.isRemovedSentinel ? (
                  <span title={group.root} className="min-w-0 flex-1 truncate font-normal text-muted-foreground">
                    {group.root}
                  </span>
                ) : null}
                {showRepoRemoved ? <span className="shrink-0 rounded-full bg-muted px-1.5 py-0.5 text-xs font-medium text-muted-foreground">Removed</span> : null}
                <span className="ml-auto shrink-0 font-normal text-muted-foreground tabular-nums">{group.total} loaded</span>
              </summary>
            }
          >
            {singleWorktree ? (
              <div className="flex flex-col gap-1">{group.worktrees[0].items.map(renderJobRow)}</div>
            ) : (
              <div className="flex flex-col gap-1 pl-3">
                {group.worktrees.map((worktree) => {
                  const worktreeHasSelected = selectedId !== null && worktree.items.some((job) => job.id === selectedId);
                  return (
                    <CollapsibleGroup
                      key={worktree.key || "worktree"}
                      defaultOpen={!worktree.removed}
                      reveal={worktreeHasSelected}
                      className="group/wt space-y-1"
                      summary={
                        <summary className="flex cursor-pointer select-none items-center gap-2 list-none px-1 py-1 text-xs font-medium text-foreground [&::-webkit-details-marker]:hidden">
                          <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground transition-transform group-open/wt:rotate-90" />
                          <span title={worktree.root || undefined} className="min-w-0 truncate">
                            {worktree.label}
                          </span>
                          {worktree.removed ? <span className="shrink-0 rounded-full bg-muted px-1.5 py-0.5 text-xs font-medium text-muted-foreground">Removed</span> : null}
                          <span className="ml-auto shrink-0 font-normal text-muted-foreground tabular-nums">{worktree.items.length} loaded</span>
                        </summary>
                      }
                    >
                      <div className="flex flex-col gap-1">{worktree.items.map(renderJobRow)}</div>
                    </CollapsibleGroup>
                  );
                })}
              </div>
            )}
          </CollapsibleGroup>
        );
      })}
      {jobs.length === 0 && !loading && !error && <p className="px-1 text-sm text-muted-foreground">No jobs found.</p>}
    </nav>
  );
}
