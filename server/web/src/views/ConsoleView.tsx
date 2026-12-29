import { Button } from "@/components/ui/button";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import type { JobDetail as Detail, JobPage, JobSummary, OutputPage, Overview } from "../api";
import { InAppLink } from "../components/InAppLink";
import { JobDetail } from "../components/JobDetail";
import { JobFilters } from "../components/JobFilters";
import { JobList } from "../components/JobList";
import { useMediaQuery } from "../hooks/useMediaQuery";
import { jobTitle } from "../lib/jobs";
import { type DashboardTab, jobPath } from "../router";
import type { RunStats, TranscriptRow } from "../transcript/reduce";

export type ConsoleViewProps = {
  jobs: JobSummary[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  onBack: () => void;
  filters: Record<string, string>;
  options: JobPage["options"];
  onFilter: (key: string, value: string) => void;
  detail: Detail | null;
  events: readonly TranscriptRow[];
  stats?: RunStats | null;
  tab: DashboardTab;
  onTabChange: (tab: DashboardTab) => void;
  actions: React.ReactNode;
  announcement: string;
  listLoading?: boolean;
  listError?: string | null;
  detailLoading?: boolean;
  detailError?: { status?: number; message?: string } | null;
  outputStatus?: OutputPage | null;
  outputLoading?: boolean;
  outputError?: string | null;
  nextCursor?: string | null;
  loadingMore?: boolean;
  onLoadMore?: () => void;
  /** Fills the detail pane while no job is selected. */
  overview?: Overview | null;
  /** The board URL of the selected job, for the detail header. */
  boardHref?: string | null;
  onNavigate?: (path: string) => void;
};

const EMPTY_PANE_ROWS = 5;

type PaneJob = { id: string; agent: string | null; title?: string | null };

function PaneList({ label, empty, jobs, onSelect }: { label: string; empty: string; jobs: PaneJob[]; onSelect: (id: string) => void }) {
  return (
    <div className="flex flex-col gap-1">
      <h2 className="text-sm font-semibold">{label}</h2>
      {jobs.length === 0 ? (
        <p className="text-sm text-muted-foreground">{empty}</p>
      ) : (
        <ul aria-label={label} className="flex flex-col divide-y divide-border">
          {jobs.slice(0, EMPTY_PANE_ROWS).map((job) => (
            <li key={job.id} className="flex h-9 min-w-0 items-center">
              <InAppLink href={jobPath(job.id)} onNavigate={() => onSelect(job.id)} className="min-w-0 truncate text-sm underline-offset-4 hover:underline">
                {jobTitle(job).text}
              </InAppLink>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function ConsoleView({
  jobs,
  selectedId,
  onSelect,
  onBack,
  filters,
  options,
  onFilter,
  detail,
  events,
  stats,
  tab,
  onTabChange,
  actions,
  announcement,
  listLoading,
  listError,
  detailLoading,
  detailError,
  outputStatus,
  outputLoading,
  outputError,
  nextCursor,
  loadingMore,
  onLoadMore,
  overview,
  boardHref,
  onNavigate,
}: ConsoleViewProps) {
  const wide = useMediaQuery("(min-width: 48rem)");

  const listContent = (
    <>
      <JobList jobs={jobs} selectedId={selectedId} onSelect={onSelect} loading={listLoading} error={listError} />
      {nextCursor && (
        <Button variant="secondary" className="shrink-0" disabled={loadingMore} onClick={onLoadMore}>
          {loadingMore ? "Loading jobs…" : "Load more jobs"}
        </Button>
      )}
    </>
  );
  const detailContent = (
    <>
      <JobDetail
        detail={detail}
        events={events}
        stats={stats}
        tab={tab}
        onTabChange={onTabChange}
        actions={actions}
        boardHref={boardHref}
        onNavigate={onNavigate}
        loading={detailLoading}
        error={detailError}
        emptyContent={
          overview && (
            <>
              <PaneList label="Running jobs" empty="No jobs are running." jobs={overview.active.filter((job) => job.state === "running")} onSelect={onSelect} />
              <PaneList label="Recent failures" empty="No failures in the last 24 hours." jobs={overview.recent_failures.jobs} onSelect={onSelect} />
            </>
          )
        }
        outputStatus={outputStatus}
        outputLoading={outputLoading}
        outputError={outputError}
      />
      <div
        className={announcement ? "mt-2 shrink-0 text-sm text-muted-foreground" : "shrink-0 text-sm text-muted-foreground"}
        role="status"
        aria-live="polite"
        aria-label="Announcements"
      >
        {announcement}
      </div>
    </>
  );

  if (!wide) {
    const activeFilters = Object.values(filters).filter(Boolean).length;
    return (
      <section aria-label="Job console" className="flex flex-1 min-h-0 flex-col gap-3">
        {selectedId ? (
          <>
            <Button variant="ghost" className="shrink-0 self-start" onClick={onBack}>
              All jobs
            </Button>
            <div className="flex flex-1 min-h-80 flex-col">
              <div className="flex h-full min-h-0 flex-1 flex-col overflow-hidden rounded-lg bg-card p-4 shadow-card">{detailContent}</div>
            </div>
          </>
        ) : (
          <>
            <details className="shrink-0 rounded-lg bg-card shadow-card">
              <summary className="flex min-h-10 cursor-pointer items-center px-3 text-sm font-medium">{activeFilters ? `Filters (${activeFilters})` : "Filters"}</summary>
              <div className="p-3 pt-0">
                <JobFilters filters={filters} options={options} onChange={onFilter} />
              </div>
            </details>
            <div className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto rounded-lg bg-card p-3 shadow-card">{listContent}</div>
            <div className="shrink-0 text-sm text-muted-foreground" role="status" aria-live="polite" aria-label="Announcements">
              {announcement}
            </div>
          </>
        )}
      </section>
    );
  }

  return (
    <section aria-label="Job console" className="flex flex-1 min-h-0 flex-col gap-3">
      <div className="shrink-0">
        <JobFilters filters={filters} options={options} onChange={onFilter} />
      </div>
      <div className="flex flex-1 min-h-80 flex-col">
        <ResizablePanelGroup direction="horizontal" autoSaveId="refract-console-split" className="h-full min-h-0 flex-1">
          <ResizablePanel id="job-list" order={1} defaultSize={35} minSize={20} className="min-h-0">
            <div className="flex h-full min-h-0 flex-col gap-2 overflow-y-auto rounded-lg bg-card p-3 shadow-card">{listContent}</div>
          </ResizablePanel>
          <ResizableHandle aria-label="Resize job list and detail" />
          <ResizablePanel id="job-detail" order={2} defaultSize={65} minSize={30} className="min-h-0">
            <div className="flex h-full min-h-0 flex-col overflow-hidden rounded-lg bg-card p-4 shadow-card">{detailContent}</div>
          </ResizablePanel>
        </ResizablePanelGroup>
      </div>
    </section>
  );
}
