import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import type { DashboardApiError } from "../api";
import { JobActions, type JobActionsHandle } from "../components/JobActions";
import { JobDetail } from "../components/JobDetail";
import { JobFilters } from "../components/JobFilters";
import { JobList } from "../components/JobList";
import { SplitView } from "../components/SplitView";
import { useJobDetail } from "../hooks/queries";
import { useJobActions } from "../hooks/useJobActions";
import { useJobPages } from "../hooks/useJobPages";
import { useJobTranscript } from "../hooks/useJobTranscript";
import { useJobViewKeyboard } from "../keyboard";
import { groupByProject } from "../lib/jobs";
import { type DashboardTab, JOBS_PATH, jobPath } from "../router";
import type { TranscriptRow } from "../transcript/reduce";

const NO_ROWS: readonly TranscriptRow[] = [];
const JOBS_FALLBACK_SCOPES = ["detail", "jobs", "list"] as const;

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

export type JobsViewProps = {
  jobId: string | null;
  filters: Record<string, string>;
  tab: DashboardTab;
  onNavigate: (path: string, options?: { replace?: boolean }) => void;
  onFilter: (key: string, value: string) => void;
  onTabChange: (tab: DashboardTab) => void;
};

function listPathWithoutJob(): string {
  const url = new URL(location.href);
  if (url.pathname.startsWith(`${JOBS_PATH}/`)) {
    return `${JOBS_PATH}${url.search}`;
  }
  if (url.searchParams.has("job")) {
    url.searchParams.delete("job");
    return `${url.pathname}${url.search}`;
  }
  return `${JOBS_PATH}${url.search}`;
}

function jobsUrlWithJob(id: string): string {
  const url = new URL(location.href);
  url.searchParams.delete("job");
  return `${jobPath(id)}${url.search}`;
}

export function JobsView({ jobId, filters, tab, onNavigate, onFilter, onTabChange }: JobsViewProps) {
  const [announcement, setAnnouncement] = useState("");
  const [announcementSeq, setAnnouncementSeq] = useState(0);
  const sectionRef = useRef<HTMLElement>(null);
  const detailRef = useRef<HTMLElement>(null);
  const actionsRef = useRef<JobActionsHandle>(null);
  const scrollSelectedRef = useRef(false);

  const announce = useCallback((message: string) => {
    setAnnouncement(message);
    setAnnouncementSeq((seq) => seq + 1);
  }, []);

  const clearSelection = useCallback(() => {
    onNavigate(listPathWithoutJob(), { replace: true });
    announce("Job not found");
  }, [onNavigate, announce]);

  const closeDetail = useCallback(() => {
    announce("");
    onNavigate(listPathWithoutJob());
  }, [onNavigate, announce]);

  const pages = useJobPages(filters);
  const orderedJobIds = useMemo(() => groupByProject(pages.jobs, (job) => job.project_root).flatMap((group) => group.items.map((job) => job.id)), [pages.jobs]);
  const detailQuery = useJobDetail(jobId, { onNotFound: clearSelection });
  const detail = detailQuery.data?.id === jobId ? detailQuery.data : null;
  const detailError = detailQuery.error instanceof Error ? { status: (detailQuery.error as DashboardApiError).status, message: detailQuery.error.message } : null;

  const output = useJobTranscript(jobId);
  const outputCurrent = output.jobId === jobId;
  const outputRows = outputCurrent ? output.rows : NO_ROWS;

  useEffect(() => {
    const onPopState = () => announce("");
    addEventListener("popstate", onPopState);
    return () => removeEventListener("popstate", onPopState);
  }, [announce]);

  useEffect(() => {
    if (pages.loadMoreError) announce(pages.loadMoreError);
  }, [pages.loadMoreError, announce]);

  const prevListErrorRef = useRef<unknown>(null);
  useEffect(() => {
    if (pages.error && !prevListErrorRef.current) {
      announce(messageOf(pages.error) ?? "Failed to refresh jobs.");
    }
    prevListErrorRef.current = pages.error;
  }, [pages.error, announce]);

  useEffect(() => {
    if (!scrollSelectedRef.current || !jobId) return;
    scrollSelectedRef.current = false;
    const selected = sectionRef.current?.querySelector<HTMLElement>('nav[aria-label="Jobs"] button[aria-current="page"]');
    selected?.scrollIntoView?.({ block: "nearest" });
  }, [jobId]);

  const selectJob = useCallback(
    (id: string, options?: { replace?: boolean }) => {
      announce("");
      const next = jobsUrlWithJob(id);
      if (options) onNavigate(next, options);
      else onNavigate(next);
    },
    [onNavigate, announce],
  );

  const selectJobByKey = useCallback(
    (id: string, options?: { replace?: boolean }) => {
      scrollSelectedRef.current = true;
      selectJob(id, options);
    },
    [selectJob],
  );

  const followRetry = useCallback((id: string) => onNavigate(jobsUrlWithJob(id)), [onNavigate]);

  const jobActions = useJobActions({
    jobId,
    announce,
    onRetried: followRetry,
  });

  useJobViewKeyboard({
    orderedJobIds,
    jobId,
    detail,
    busy: jobActions.busy,
    announce,
    onSelectJob: selectJobByKey,
    onTabChange,
    onFocusDetail: () => detailRef.current?.focus(),
    onOpenCancel: () => actionsRef.current?.openCancel(),
    onRetry: () => {
      void jobActions.retry();
    },
    onOpenAnswer: () => actionsRef.current?.openAnswer(),
    onFocusSearch: () => {
      const input = sectionRef.current?.querySelector<HTMLInputElement>("#job-search");
      if (!input) return false;
      input.focus();
      input.select();
      return true;
    },
    fallbackScopes: JOBS_FALLBACK_SCOPES,
  });

  return (
    <section ref={sectionRef} aria-label="Jobs" className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <JobFilters filters={filters} options={pages.options} onChange={onFilter} />
      <SplitView
        hasDetail={Boolean(jobId)}
        onCloseDetail={closeDetail}
        listLabel="Job list"
        resizeLabel="Resize job list and detail"
        backLabel="Back to jobs"
        list={
          <div className="flex flex-col">
            <JobList jobs={pages.jobs} selectedId={jobId} onSelect={selectJob} loading={pages.loading} error={messageOf(pages.error)} />
            {pages.nextCursor && (
              <div className="border-t border-divider p-2">
                <Button variant="secondary" size="sm" className="w-full" disabled={pages.loadingMore} onClick={() => void pages.loadMore()}>
                  {pages.loadingMore ? "Loading jobs…" : "Load more jobs"}
                </Button>
              </div>
            )}
          </div>
        }
        detail={
          <JobDetail
            detail={detail}
            detailRef={detailRef}
            events={outputRows}
            stats={outputCurrent ? output.stats : null}
            tab={tab}
            onTabChange={onTabChange}
            actions={
              <JobActions
                actionsRef={actionsRef}
                jobId={jobId ?? undefined}
                state={detail?.state}
                pendingQuestion={detail?.pending_question ?? null}
                busy={jobActions.busy}
                onCancel={jobActions.cancel}
                onRetry={jobActions.retry}
                onAnswer={jobActions.answer}
              />
            }
            loading={detailQuery.isLoading}
            error={detailError}
            outputStatus={outputCurrent ? output.status : null}
            outputLoading={outputCurrent ? output.loading : Boolean(jobId)}
            outputError={outputCurrent ? messageOf(output.error) : null}
          />
        }
      />
      <div
        className={announcement ? "shrink-0 border-t border-divider bg-card px-4 py-1.5 text-[0.8125rem] text-muted-foreground" : "sr-only"}
        role="status"
        aria-live="polite"
        aria-label="Announcements"
      >
        {announcement ? <span key={announcementSeq}>{announcement}</span> : null}
      </div>
    </section>
  );
}
