import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { DashboardApiError, JobSummary, StatsDays, StatsResponse } from "./api";
import { JobActions } from "./components/JobActions";
import { QuotaStrip } from "./components/QuotaStrip";
import { UpdateBanner } from "./components/UpdateBanner";
import { ViewNav } from "./components/ViewNav";
import {
  useBoard,
  useBoardDiff,
  useBoards,
  useCloseProgress,
  useJobDetail,
  useLoginRequired,
  useLogout,
  useOverview,
  useQuotas,
  useRefreshQuotas,
  useSession,
  useStats,
  useTargets,
  useUpdate,
} from "./hooks/queries";
import { useJobActions } from "./hooks/useJobActions";
import { useJobPages } from "./hooks/useJobPages";
import { useJobTranscript } from "./hooks/useJobTranscript";
import { useServerEvents } from "./hooks/useServerEvents";
import { type DashboardTab, daysUrl, jobPath, readRoute, routeRedirect, tabUrl } from "./router";
import type { TranscriptRow } from "./transcript/reduce";
import { BoardsView, type DiffRange } from "./views/BoardsView";
import { ConsoleView } from "./views/ConsoleView";
import { LoginView } from "./views/LoginView";
import { type OverviewAnchor, OverviewView } from "./views/OverviewView";

const CONSOLE_PATH = "/dashboard/jobs";
const NO_ROWS: readonly TranscriptRow[] = [];

/** Runs a user-initiated update inside a View Transition when the browser supports it and motion is allowed. */
function withViewTransition(update: () => void) {
  const canAnimate = typeof document.startViewTransition === "function" && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (canAnimate) document.startViewTransition(() => flushSync(update));
  else update();
}

function locationAnchor(seq: number): OverviewAnchor | null {
  let id = location.hash.slice(1);
  try {
    id = decodeURIComponent(id);
  } catch {
    // A malformed escape keeps the raw text, which names no section.
  }
  return id ? { id, seq } : null;
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

export function App() {
  const [route, setRoute] = useState(() => readRoute());
  const [announcement, setAnnouncement] = useState("");

  const anchorSeq = useRef(0);
  const [anchor, setAnchor] = useState<OverviewAnchor | null>(() => locationAnchor(0));

  const syncLocationRoute = useCallback(() => {
    anchorSeq.current += 1;
    setAnchor(locationAnchor(anchorSeq.current));
    const redirect = routeRedirect(new URL(location.href));
    if (redirect) history.replaceState({}, "", redirect);
    setRoute(readRoute(new URL(location.href)));
  }, []);

  const navigate = useCallback(
    (path: string, { keepAnnouncement = false, replace = false } = {}) => {
      if (replace) history.replaceState({}, "", path);
      else history.pushState({}, "", path);
      syncLocationRoute();
      if (!keepAnnouncement) setAnnouncement("");
    },
    [syncLocationRoute],
  );

  const clearSelection = useCallback(() => {
    navigate(CONSOLE_PATH + location.search, { keepAnnouncement: true, replace: true });
    setAnnouncement("Job not found");
  }, [navigate]);

  const clearHiddenSelection = useCallback(() => {
    navigate(CONSOLE_PATH + location.search, { keepAnnouncement: true, replace: true });
  }, [navigate]);

  const isOverview = route.view === "overview";
  const isConsole = route.view === "console";
  const isBoards = route.view === "boards";
  const boardId = isBoards ? (route.boardId ?? null) : null;

  const quotasQuery = useQuotas();
  const updateQuery = useUpdate();
  const refreshQuotasMutation = useRefreshQuotas();
  const refreshFailedAt = refreshQuotasMutation.error ? refreshQuotasMutation.submittedAt : 0;
  const activeRefreshError = refreshQuotasMutation.error && refreshFailedAt >= quotasQuery.dataUpdatedAt ? refreshQuotasMutation.error : null;
  const quotasErrorSource = activeRefreshError ?? quotasQuery.error;
  const quotasError = quotasErrorSource ? (messageOf(quotasErrorSource) ?? "Unable to load quotas.") : null;
  const { mutate: mutateRefreshQuotas, isPending: refreshQuotasPending } = refreshQuotasMutation;
  const refreshQuotas = useCallback(() => {
    if (refreshQuotasPending) return;
    mutateRefreshQuotas();
  }, [mutateRefreshQuotas, refreshQuotasPending]);

  const pages = useJobPages(route.filters, undefined, isConsole);
  const latestJobsRef = useRef(pages.jobs);
  latestJobsRef.current = pages.jobs;
  const showDismissedRef = useRef(route.filters.show_dismissed === "1");
  showDismissedRef.current = route.filters.show_dismissed === "1";
  const pendingHideCheckRef = useRef<{ jobId: string; prevJobs: JobSummary[] } | null>(null);

  const overviewQuery = useOverview({ enabled: isOverview });
  const { mutateAsync: closeProgress } = useCloseProgress();
  const overviewError = overviewQuery.error ? (messageOf(overviewQuery.error) ?? "Unable to load overview.") : null;

  const targetsQuery = useTargets({ enabled: isOverview });
  const targetsError = targetsQuery.error ? (messageOf(targetsQuery.error) ?? "Unable to load targets.") : null;

  const statsQuery = useStats(route.days, { enabled: isOverview });
  const statsError = statsQuery.error ? (messageOf(statsQuery.error) ?? "Unable to load usage.") : null;
  // A failed request for a new range drops the placeholder data, so keep the last good response for the Overview panels.
  const [lastGoodStats, setLastGoodStats] = useState<StatsResponse | null>(null);
  if (statsQuery.data && statsQuery.data !== lastGoodStats) setLastGoodStats(statsQuery.data);

  const detailQuery = useJobDetail(route.jobId, { onNotFound: clearSelection });
  const detail = detailQuery.data?.id === route.jobId ? detailQuery.data : null;
  const detailError = detailQuery.error instanceof Error ? { status: (detailQuery.error as DashboardApiError).status, message: detailQuery.error.message } : null;

  const output = useJobTranscript(route.jobId);
  const outputCurrent = output.jobId === route.jobId;
  const outputRows = outputCurrent ? output.rows : NO_ROWS;

  const boardsQuery = useBoards({ enabled: isBoards && !boardId });
  const boardQuery = useBoard(boardId);
  const [diffRange, setDiffRange] = useState<(DiffRange & { boardId: string }) | null>(null);
  const activeDiffRange = diffRange && diffRange.boardId === boardId ? diffRange : null;
  const diffQuery = useBoardDiff(boardId, activeDiffRange);
  const showDiff = useCallback(
    (range: DiffRange) => {
      if (boardId) setDiffRange({ ...range, boardId });
    },
    [boardId],
  );

  const connectionState = useServerEvents();

  const session = useSession().data;
  const logout = useLogout();
  const loginRequiredError = useLoginRequired();
  const remoteSession = session?.login_required === true && session.authenticated;
  const needsLogin = loginRequiredError || (session?.login_required === true && !session.authenticated);

  useEffect(() => {
    const redirect = routeRedirect(new URL(location.href));
    if (redirect) {
      history.replaceState({}, "", redirect);
      setRoute(readRoute(new URL(location.href)));
    }
  }, []);

  useEffect(() => {
    const onPopState = () => {
      syncLocationRoute();
      setAnnouncement("");
    };
    addEventListener("popstate", onPopState);
    return () => removeEventListener("popstate", onPopState);
  }, [syncLocationRoute]);

  useEffect(() => {
    if (pages.loadMoreError) setAnnouncement(pages.loadMoreError);
  }, [pages.loadMoreError]);

  const prevListErrorRef = useRef<unknown>(null);
  useEffect(() => {
    if (pages.error && !prevListErrorRef.current) {
      setAnnouncement(messageOf(pages.error) ?? "Failed to refresh jobs.");
    }
    prevListErrorRef.current = pages.error;
  }, [pages.error]);

  const selectJob = useCallback((id: string) => withViewTransition(() => navigate(jobPath(id) + location.search)), [navigate]);

  const navigateView = useCallback((path: string) => withViewTransition(() => navigate(path)), [navigate]);

  const changeTab = useCallback((nextTab: DashboardTab) => {
    withViewTransition(() => {
      const url = tabUrl(new URL(location.href), nextTab);
      history.replaceState({}, "", url);
      setRoute(readRoute(url));
    });
  }, []);

  const changeDays = useCallback((days: StatsDays) => {
    const url = daysUrl(new URL(location.href), days);
    history.replaceState({}, "", url);
    setRoute(readRoute(url));
  }, []);

  const followRetry = useCallback((id: string) => navigate(jobPath(id) + location.search, { keepAnnouncement: true }), [navigate]);

  const handleDismissed = useCallback((jobId: string, dismissed: boolean) => {
    if (dismissed && !showDismissedRef.current) {
      pendingHideCheckRef.current = { jobId, prevJobs: latestJobsRef.current };
    }
  }, []);

  const jobActions = useJobActions({
    jobId: route.jobId,
    announce: setAnnouncement,
    onRetried: followRetry,
    onDismissed: handleDismissed,
  });

  const changeFilter = useCallback(
    (key: string, value: string) => {
      if ((key === "show_dismissed" || key === "show_removed") && !value && route.jobId) {
        pendingHideCheckRef.current = { jobId: route.jobId, prevJobs: latestJobsRef.current };
      }
      const url = new URL(location.href);
      if (value) url.searchParams.set(key, value);
      else url.searchParams.delete(key);
      url.searchParams.delete("cursor");
      history.replaceState({}, "", url);
      setRoute(readRoute(url));
    },
    [route.jobId],
  );

  useEffect(() => {
    const pending = pendingHideCheckRef.current;
    if (!pending) return;
    if (route.jobId !== pending.jobId) {
      pendingHideCheckRef.current = null;
      return;
    }
    if (pages.loading || pages.error || pages.jobs === pending.prevJobs) return;
    pendingHideCheckRef.current = null;
    const stillVisible = pages.jobs.some((job) => job.id === pending.jobId);
    const wasInList = pending.prevJobs.some((job) => job.id === pending.jobId);
    if (!stillVisible && wasInList) {
      clearHiddenSelection();
    }
  }, [route.jobId, pages.jobs, pages.loading, pages.error, clearHiddenSelection]);

  if (needsLogin) return <LoginView />;

  return (
    <div className={isConsole ? "flex h-dvh flex-col overflow-y-auto [&>.view-nav-bar]:shrink-0" : "min-h-screen"}>
      <ViewNav
        current={route.view}
        connectionState={connectionState}
        onNavigate={navigateView}
        onLogout={remoteSession ? () => logout.mutate() : undefined}
        loggingOut={logout.isPending}
        trailing={<QuotaStrip quotas={quotasQuery.data ?? null} loading={quotasQuery.isPending} error={quotasError} onNavigate={navigateView} />}
      />
      <UpdateBanner update={updateQuery.data ?? null} />
      {route.view === "overview" ? (
        <OverviewView
          overview={overviewQuery.data ?? null}
          overviewFetchedAt={overviewQuery.dataUpdatedAt || undefined}
          overviewLoading={overviewQuery.isLoading}
          overviewError={overviewError}
          targets={targetsQuery.data ?? null}
          targetsLoading={targetsQuery.isLoading}
          targetsError={targetsError}
          stats={statsQuery.data ?? lastGoodStats}
          statsLoading={statsQuery.isLoading}
          statsError={statsError}
          days={route.days}
          onDaysChange={changeDays}
          quotas={quotasQuery.data ?? null}
          quotasLoading={quotasQuery.isPending}
          quotasError={quotasError}
          quotasRefreshing={refreshQuotasMutation.isPending}
          onRefreshQuotas={refreshQuotas}
          onCloseProgress={closeProgress}
          onNavigate={navigateView}
          anchor={anchor}
        />
      ) : isBoards ? (
        <BoardsView
          boardId={boardId}
          boards={boardsQuery.data?.boards ?? null}
          boardsLoading={boardsQuery.isLoading}
          boardsError={boardsQuery.error ? (messageOf(boardsQuery.error) ?? "Unable to load boards.") : null}
          detail={boardQuery.data?.board.id === boardId ? boardQuery.data : null}
          detailLoading={boardQuery.isLoading}
          detailError={boardQuery.error ? (messageOf(boardQuery.error) ?? "Unable to load the board.") : null}
          diff={activeDiffRange ? (diffQuery.data ?? null) : null}
          diffLoading={diffQuery.isFetching}
          diffError={diffQuery.error ? (messageOf(diffQuery.error) ?? "Unable to load the diff.") : null}
          onDiff={showDiff}
          onNavigate={navigateView}
        />
      ) : (
        <main className="mx-auto flex w-full max-w-[1600px] flex-1 min-h-0 flex-col gap-3 px-4 py-4 sm:px-6">
          <header className={route.jobId ? "flex shrink-0 items-center justify-between max-sm:hidden" : "flex shrink-0 items-center justify-between"}>
            <h1 className="text-2xl font-semibold tracking-tight">Refract dashboard</h1>
          </header>
          <ConsoleView
            jobs={pages.jobs}
            selectedId={route.jobId}
            onSelect={selectJob}
            onBack={() => navigateView(CONSOLE_PATH + location.search)}
            filters={route.filters}
            options={pages.options}
            onFilter={changeFilter}
            detail={detail}
            events={outputRows}
            stats={outputCurrent ? output.stats : null}
            tab={route.tab}
            onTabChange={changeTab}
            announcement={announcement}
            listLoading={pages.loading}
            listError={messageOf(pages.error)}
            detailLoading={detailQuery.isLoading}
            detailError={detailError}
            outputStatus={outputCurrent ? output.status : null}
            outputLoading={outputCurrent ? output.loading : Boolean(route.jobId)}
            outputError={outputCurrent ? messageOf(output.error) : null}
            nextCursor={pages.nextCursor}
            loadingMore={pages.loadingMore}
            onLoadMore={() => void pages.loadMore()}
            actions={
              <JobActions
                jobId={route.jobId ?? undefined}
                state={detail?.state}
                dismissed={detail?.dismissed}
                pendingQuestion={detail?.pending_question ?? null}
                busy={jobActions.busy}
                onCancel={jobActions.cancel}
                onRetry={jobActions.retry}
                onAnswer={jobActions.answer}
                onDismiss={jobActions.dismiss}
              />
            }
          />
        </main>
      )}
    </div>
  );
}
