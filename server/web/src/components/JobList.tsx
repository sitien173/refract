import { ChevronRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { JobSummary } from "../api";
import { groupByProject, type JobStateTone, jobFailureKind, jobLabel, jobStateTone } from "../lib/jobs";

type JobListProps = {
  jobs: JobSummary[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  loading?: boolean;
  error?: string | null;
};

function stateDotClass(tone: JobStateTone): string {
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

function stateBadgeClass(tone: JobStateTone, selected: boolean): string {
  if (selected) {
    switch (tone) {
      case "success":
        return "bg-card text-success";
      case "destructive":
        return "bg-card text-destructive";
      case "warning":
        return "bg-card text-warning";
      case "primary":
        return "bg-card text-primary";
      case "muted":
        return "bg-card/90 text-muted-foreground";
    }
  }
  switch (tone) {
    case "success":
      return "bg-success/12 text-success";
    case "destructive":
      return "bg-error-surface text-destructive";
    case "warning":
      return "bg-warning-surface text-warning";
    case "primary":
      return "bg-primary/12 text-primary";
    case "muted":
      return "bg-muted text-muted-foreground";
  }
}

export function JobList({ jobs, selectedId, onSelect, loading = false, error = null }: JobListProps) {
  const groups = groupByProject(jobs, (job) => job.project_root);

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
      {groups.map((group) => (
        <details key={group.root || "no-project"} open className="group space-y-1">
          <summary className="flex cursor-pointer select-none items-center gap-2 list-none px-1 py-1 text-xs font-semibold text-foreground [&::-webkit-details-marker]:hidden">
            <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground transition-transform group-open:rotate-90" />
            <span className="shrink-0 whitespace-nowrap">{group.name}</span>
            {group.root ? (
              <span title={group.root} className="min-w-0 truncate font-normal text-muted-foreground">
                {group.root}
              </span>
            ) : null}
            <span className="ml-auto shrink-0 font-normal text-muted-foreground tabular-nums">
              {group.items.length}
              <span className="sr-only">{group.items.length === 1 ? " job" : " jobs"}</span>
            </span>
          </summary>
          <div className="flex flex-col gap-1">
            {group.items.map((job) => {
              const { title, meta } = jobLabel(job);
              const isSelected = job.id === selectedId;
              const tone = jobStateTone(job.state);
              const failureKind = jobFailureKind(job);
              return (
                <Button
                  key={job.id}
                  className="relative h-auto min-h-9 w-full flex-col items-start justify-start gap-1 py-2 text-left whitespace-normal break-all"
                  variant={isSelected ? "default" : "ghost"}
                  aria-current={isSelected ? "page" : undefined}
                  onClick={() => onSelect(job.id)}
                >
                  <span className="flex w-full items-start justify-between gap-2">
                    <span className="min-w-0 font-medium">{title}</span>{" "}
                    <span
                      data-state-tone={tone}
                      className={cn("inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium leading-tight", stateBadgeClass(tone, isSelected))}
                    >
                      <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateDotClass(tone))} />
                      <span>{job.state}</span>
                    </span>
                  </span>
                  {meta && (
                    <>
                      {" "}
                      <span className={cn("text-xs", isSelected ? "text-primary-foreground/80" : "text-muted-foreground")}>{meta}</span>
                    </>
                  )}
                  {failureKind && (
                    <>
                      {" "}
                      <span className={cn("text-xs font-medium", isSelected ? "text-primary-foreground/90" : "text-destructive")}>{failureKind}</span>
                    </>
                  )}
                </Button>
              );
            })}
          </div>
        </details>
      ))}
      {jobs.length === 0 && !loading && !error && <p className="px-1 text-sm text-muted-foreground">No jobs found.</p>}
    </nav>
  );
}
