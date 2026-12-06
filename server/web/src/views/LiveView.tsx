import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { DashboardApiError, JobSummary } from "../api";
import { JobActions, type JobActionsHandle } from "../components/JobActions";
import { JobDetail } from "../components/JobDetail";
import { JobList } from "../components/JobList";
import { SplitView } from "../components/SplitView";
import { useJobDetail, useLiveJobs } from "../hooks/queries";
import { useJobActions } from "../hooks/useJobActions";
import { useJobTranscript } from "../hooks/useJobTranscript";
import { useJobViewKeyboard } from "../keyboard";
import { type DashboardTab, LIVE_PATH } from "../router";
import type { TranscriptRow } from "../transcript/reduce";

const NO_JOBS: JobSummary[] = [];
const NO_ROWS: readonly TranscriptRow[] = [];
const LIVE_FALLBACK_SCOPES = ["detail", "list"] as const;

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

export type LiveViewProps = {
  jobId: string | null;
  tab: DashboardTab;
  onNavigate: (path: string, options?: { replace?: boolean }) => void;
  onTabChange: (tab: DashboardTab) => void;
};

function liveUrlWithJob(id: string): string {
  const current = new URL(location.href);
  const query = new URLSearchParams();
  query.set("job", id);
  const tab = current.searchParams.get("tab");
  if (tab) query.set("tab", tab);
  return `${LIVE_PATH}?${query}`;
}

function livePathWithoutJob(): string {
  return LIVE_PATH;
}

export function LiveView({ jobId, tab, onNavigate, onTabChange }: LiveViewProps) {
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
    onNavigate(livePathWithoutJob(), { replace: true });
    announce("Job not found");
  }, [onNavigate, announce]);

  const closeDetail = useCallback(() => {
    announce("");
    onNavigate(livePathWithoutJob());
  }, [onNavigate, announce]);

  const liveQuery = useLiveJobs();
  const jobs = liveQuery.data ?? NO_JOBS;
  const orderedJobIds = useMemo(() => jobs.map((job) => job.id), [jobs]);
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

  const prevListErrorRef = useRef<unknown>(null);
  useEffect(() => {
    if (liveQuery.error && !prevListErrorRef.current) {
      announce(messageOf(liveQuery.error) ?? "Failed to refresh jobs.");
    }
    prevListErrorRef.current = liveQuery.error;
  }, [liveQuery.error, announce]);

  useEffect(() => {
    if (!scrollSelectedRef.current || !jobId) return;
    scrollSelectedRef.current = false;
    const selected = sectionRef.current?.querySelector<HTMLElement>('nav[aria-label="Live jobs"] button[aria-current="page"]');
    selected?.scrollIntoView?.({ block: "nearest" });
  }, [jobId]);

  const selectJob = useCallback(
    (id: string, options?: { replace?: boolean }) => {
      announce("");
      const next = liveUrlWithJob(id);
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

  const followRetry = useCallback((id: string) => onNavigate(liveUrlWithJob(id)), [onNavigate]);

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
    fallbackScopes: LIVE_FALLBACK_SCOPES,
  });

  return (
    <section ref={sectionRef} aria-label="Live" className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <SplitView
        hasDetail={Boolean(jobId)}
        onCloseDetail={closeDetail}
        listLabel="Job list"
        resizeLabel="Resize job list and detail"
        backLabel="Back to live"
        list={
          <JobList
            jobs={jobs}
            selectedId={jobId}
            onSelect={selectJob}
            loading={liveQuery.isPending}
            error={messageOf(liveQuery.error)}
            grouped={false}
            navLabel="Live jobs"
            emptyText="No active jobs."
          />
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
