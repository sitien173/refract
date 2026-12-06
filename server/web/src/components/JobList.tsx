import { ChevronRight, CircleHelp } from "lucide-react";
import { cn } from "@/lib/utils";
import type { JobSummary } from "../api";
import { groupByProject, jobLabel } from "../lib/jobs";

type JobListProps = {
  jobs: JobSummary[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  loading?: boolean;
  error?: string | null;
  grouped?: boolean;
  navLabel?: string;
  emptyText?: string;
};

function stateDotClass(state: string): string {
  switch (state) {
    case "running":
      return "bg-status-running";
    case "succeeded":
      return "bg-status-succeeded";
    case "failed":
      return "bg-status-failed";
    case "interrupted":
      return "bg-status-warning";
    default:
      return "bg-status-neutral";
  }
}

function renderJobRow(job: JobSummary, selectedId: string | null, onSelect: (id: string) => void) {
  const { title, meta } = jobLabel(job);
  const isSelected = job.id === selectedId;
  return (
    <button
      key={job.id}
      type="button"
      aria-current={isSelected ? "page" : undefined}
      onClick={() => onSelect(job.id)}
      className={cn(
        "flex h-7 w-full items-center gap-2 border-b border-divider px-2.5 text-left text-[0.8125rem] leading-none select-none",
        isSelected ? "bg-primary text-primary-foreground" : "text-foreground hover:bg-accent",
      )}
    >
      <span className="min-w-0 flex-1 truncate font-medium">{title}</span>{" "}
      {meta ? <span className={cn("max-w-[45%] shrink-0 truncate", isSelected ? "text-primary-foreground" : "text-muted-foreground")}>{meta}</span> : null}{" "}
      {job.has_pending_question ? (
        <>
          <span
            className={cn(
              "inline-flex shrink-0 items-center gap-1 rounded-sm px-1.5 py-0.5 text-[0.8125rem] font-medium leading-none",
              isSelected ? "border border-primary-foreground text-primary-foreground" : "bg-warning-surface text-warning-foreground",
            )}
          >
            <CircleHelp aria-hidden="true" className="size-3.5 shrink-0" />
            <span>Waiting</span>
          </span>{" "}
        </>
      ) : null}
      <span className={cn("inline-flex shrink-0 items-center gap-1.5", isSelected ? "text-primary-foreground" : "text-muted-foreground")}>
        <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", stateDotClass(job.state), isSelected && "ring-1 ring-primary-foreground")} />
        <span>{job.state}</span>
      </span>
    </button>
  );
}

export function JobList({ jobs, selectedId, onSelect, loading = false, error = null, grouped = true, navLabel = "Jobs", emptyText = "No jobs found." }: JobListProps) {
  const groups = grouped ? groupByProject(jobs, (job) => job.project_root) : null;

  return (
    <nav aria-label={navLabel} className="flex flex-col">
      {error && (
        <div role="alert" className="callout callout-error m-2">
          {error}
        </div>
      )}
      {loading && (
        <p role="status" className="px-2.5 py-1.5 text-[0.8125rem] text-muted-foreground">
          {jobs.length ? "Refreshing jobs…" : "Loading jobs…"}
        </p>
      )}
      {groups ? (
        groups.map((group) => (
          <details key={group.root || "no-project"} open className="group">
            <summary className="flex h-7 cursor-pointer select-none items-center gap-2 list-none border-b border-divider bg-muted/40 px-2 text-[0.8125rem] font-semibold text-foreground [&::-webkit-details-marker]:hidden">
              <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground transition-transform group-open:rotate-90" />
              <span className="shrink-0">{group.name}</span>
              {group.root ? (
                <span title={group.root} className="truncate font-normal text-muted-foreground">
                  {group.root}
                </span>
              ) : null}
              <span className="ml-auto shrink-0 font-normal text-muted-foreground">
                {group.items.length}
                <span className="sr-only">{group.items.length === 1 ? " job" : " jobs"}</span>
              </span>
            </summary>
            <div className="flex flex-col">{group.items.map((job) => renderJobRow(job, selectedId, onSelect))}</div>
          </details>
        ))
      ) : (
        <div className="flex flex-col">{jobs.map((job) => renderJobRow(job, selectedId, onSelect))}</div>
      )}
      {jobs.length === 0 && !loading && !error && <p className="px-2.5 py-2 text-[0.8125rem] text-muted-foreground">{emptyText}</p>}
    </nav>
  );
}
