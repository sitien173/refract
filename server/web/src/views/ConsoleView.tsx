import { Button } from "@/components/ui/button";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import type { JobDetail as Detail, JobPage, JobSummary, OutputPage } from "../api";
import { JobDetail } from "../components/JobDetail";
import { JobFilters } from "../components/JobFilters";
import { JobList } from "../components/JobList";
import type { DashboardTab } from "../router";
import type { RunStats, TranscriptRow } from "../transcript/reduce";

export type ConsoleViewProps = {
  jobs: JobSummary[];
  selectedId: string | null;
  onSelect: (id: string) => void;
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
};

export function ConsoleView({
  jobs,
  selectedId,
  onSelect,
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
}: ConsoleViewProps) {
  return (
    <section aria-label="Job console" className="flex flex-1 min-h-0 flex-col gap-3">
      <div className="shrink-0">
        <JobFilters filters={filters} options={options} onChange={onFilter} />
      </div>
      <div className="flex flex-1 min-h-80 flex-col">
        <ResizablePanelGroup direction="horizontal" className="h-full min-h-0 flex-1">
          <ResizablePanel defaultSize={35} minSize={20} className="min-h-0">
            <div className="flex h-full min-h-0 flex-col gap-2 overflow-y-auto rounded-lg bg-card p-3 shadow-card">
              <JobList jobs={jobs} selectedId={selectedId} onSelect={onSelect} loading={listLoading} error={listError} />
              {nextCursor && (
                <Button variant="secondary" className="shrink-0" disabled={loadingMore} onClick={onLoadMore}>
                  {loadingMore ? "Loading jobs…" : "Load more jobs"}
                </Button>
              )}
            </div>
          </ResizablePanel>
          <ResizableHandle aria-label="Resize job list and detail" />
          <ResizablePanel defaultSize={65} minSize={30} className="min-h-0">
            <div className="flex h-full min-h-0 flex-col overflow-hidden rounded-lg bg-card p-4 shadow-card">
              <JobDetail
                detail={detail}
                events={events}
                stats={stats}
                tab={tab}
                onTabChange={onTabChange}
                actions={actions}
                loading={detailLoading}
                error={detailError}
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
            </div>
          </ResizablePanel>
        </ResizablePanelGroup>
      </div>
    </section>
  );
}
