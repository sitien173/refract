import { type InfiniteData, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { DashboardApiError, JobPage, JobSummary } from "./api";
import { CommandPalette } from "./components/CommandPalette";
import { JobActions } from "./components/JobActions";
import { QuotaStrip } from "./components/QuotaStrip";
import { UpdateBanner } from "./components/UpdateBanner";
import { ViewNav } from "./components/ViewNav";
import {
  useAttentionJobs,
  useBoard,
  useBoardDiff,
  useBoards,
  useCloseProgress,
  useJobDetail,
  useLoginRequired,
  useLogout,
  useMemoryScopes,
  useOverview,
  useQuotas,
  useSession,
  useUpdate,
} from "./hooks/queries";
import { useAttention } from "./hooks/useAttention";
import { useDocumentTitle } from "./hooks/useDocumentTitle";
import { useJobActions } from "./hooks/useJobActions";
import { useJobPages } from "./hooks/useJobPages";
import { useJobTranscript } from "./hooks/useJobTranscript";
import { useServerEvents } from "./hooks/useServerEvents";
import { boardLinkForJob } from "./lib/board";
import { loadedJobs } from "./lib/palette";
import { type DashboardTab, jobPath, readRoute, routeRedirect, tabUrl } from "./router";
import type { TranscriptRow } from "./transcript/reduce";
import { BoardsIndexView } from "./views/BoardsIndexView";
import { BoardsView, type DiffRange } from "./views/BoardsView";
import { ConsoleView } from "./views/ConsoleView";
import { LoginView } from "./views/LoginView";
import { MemoryView } from "./views/MemoryView";
import { OverviewView } from "./views/OverviewView";

const CONSOLE_PATH = "/dashboard/jobs";
const NO_ROWS: readonly TranscriptRow[] = [];

/** Runs a user-initiated update inside a View Transition when the browser supports it and motion is allowed. */
function withViewTransition(update: () => void) {
  const canAnimate = typeof document.startViewTransition === "function" && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (canAnimate) document.startViewTransition(() => flushSync(update));
  else update();
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

const EDITABLE = 'input:not([type="checkbox"], [type="radio"], [type="button"]), textarea, select, [role="combobox"], [contenteditable]:not([contenteditable="false"])';

/** Ctrl+K and Cmd+K open the command palette, except while the user types in a field. */
function usePaletteShortcut(enabled: boolean, open: boolean, setOpen: (open: boolean) => void) {
  useEffect(() => {
    if (!enabled) {
      setOpen(false);
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() !== "k" || !(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return;
      // While the palette is open, the key only keeps the browser search away.
      if (!open && event.target instanceof Element && event.target.closest(EDITABLE)) return;
      event.preventDefault();
      setOpen(true);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [enabled, open, setOpen]);
}

export function App() {
  const [route, setRoute] = useState(() => readRoute());
  const [announcement, setAnnouncement] = useState("");

  const syncLocationRoute = useCallback(() => {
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
  const quotasError = quotasQuery.error ? (messageOf(quotasQuery.error) ?? "Unable to load quotas.") : null;

  const pages = useJobPages(route.filters, undefined, isConsole);
  const latestJobsRef = useRef(pages.jobs);
  latestJobsRef.current = pages.jobs;
  const showDismissedRef = useRef(route.filters.show_dismissed === "1");
  showDismissedRef.current = route.filters.show_dismissed === "1";
  const pendingHideCheckRef = useRef<{ jobId: string; prevJobs: JobSummary[] } | null>(null);

  const overviewQuery = useOverview({ enabled: isOverview });
  const { mutateAsync: closeProgress } = useCloseProgress();
  const overviewError = overviewQuery.error ? (messageOf(overviewQuery.error) ?? "Unable to load overview.") : null;

  const detailQuery = useJobDetail(route.jobId, { onNotFound: clearSelection });
  const detail = detailQuery.data?.id === route.jobId ? detailQuery.data : null;
  const detailError = detailQuery.error instanceof Error ? { status: (detailQuery.error as DashboardApiError).status, message: detailQuery.error.message } : null;

  const output = useJobTranscript(route.jobId);
  const outputCurrent = output.jobId === route.jobId;
  const outputRows = outputCurrent ? output.rows : NO_ROWS;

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

  const sessionQuery = useSession();
  const session = sessionQuery.data;
  const logout = useLogout();
  const loginRequiredError = useLoginRequired();
  const remoteSession = session?.login_required === true && session.authenticated;
  const loggedOut = session?.login_required === true && !session.authenticated;
  const needsLogin = loginRequiredError || loggedOut;
  // These queries depend on loggedOut, not needsLogin: useLoginRequired counts only active queries, so a query that
  // its own login_required error disables would drop that error and close the login view again.
  const boardsQuery = useBoards({ enabled: !loggedOut });
  const memoryQuery = useMemoryScopes({ enabled: route.view === "memory" && !loggedOut });
  // The session comes first, so a logged-out page sends no attention request.
  const attention = useAttention({ enabled: !loggedOut && !sessionQuery.isPending });
  useDocumentTitle(attention.count);
  const [paletteOpen, setPaletteOpen] = useState(false);
  usePaletteShortcut(!needsLogin, paletteOpen, setPaletteOpen);
  // The jobs that any job list query already holds, so the palette reads and never fetches.
  const queryClient = useQueryClient();
  const paletteJobs = paletteOpen ? loadedJobs(queryClient.getQueriesData<InfiniteData<JobPage>>({ queryKey: ["jobs"] }).flatMap(([, data]) => data?.pages ?? [])) : [];
  // The repository root of the detail is null until the server maps the worktree, so a loaded list row can supply it first.
  const boardHref = detail
    ? boardLinkForJob({ ...detail, repo_root: detail.repo_root ?? pages.jobs.find((job) => job.id === detail.id)?.repo_root }, boardsQuery.data?.boards ?? [])
    : null;
  // The same query as useAttention, so the empty detail pane sends no second overview request.
  const attentionJobs = useAttentionJobs({ enabled: !loggedOut && !sessionQuery.isPending });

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
    <div className={isConsole ? "flex h-dvh flex-col overflow-y-auto lg:pl-56 [&>.view-nav-bar]:shrink-0" : "min-h-screen lg:pl-56"}>
      <ViewNav
        current={route.view}
        connectionState={connectionState}
        onNavigate={navigateView}
        onLogout={remoteSession ? () => logout.mutate() : undefined}
        loggingOut={logout.isPending}
        attentionCount={attention.count}
        boards={boardsQuery.data?.boards ?? null}
        trailing={<QuotaStrip quotas={quotasQuery.data ?? null} loading={quotasQuery.isPending} error={quotasError} />}
        onOpenPalette={() => setPaletteOpen(true)}
      />
      <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} boards={boardsQuery.data?.boards ?? []} jobs={paletteJobs} onNavigate={navigateView} />
      <UpdateBanner update={updateQuery.data ?? null} />
      {route.view === "overview" ? (
        <OverviewView
          overview={overviewQuery.data ?? null}
          overviewFetchedAt={overviewQuery.dataUpdatedAt || undefined}
          overviewLoading={overviewQuery.isLoading}
          overviewError={overviewError}
          boards={boardsQuery.data?.boards ?? null}
          boardsLoading={boardsQuery.isLoading}
          boardsError={boardsQuery.error ? (messageOf(boardsQuery.error) ?? "Unable to load boards.") : null}
          onCloseProgress={closeProgress}
          onNavigate={navigateView}
        />
      ) : route.view === "boards-index" ? (
        <BoardsIndexView
          boards={boardsQuery.data?.boards ?? null}
          loading={boardsQuery.isLoading}
          error={boardsQuery.error ? (messageOf(boardsQuery.error) ?? "Unable to load boards.") : null}
          onNavigate={navigateView}
        />
      ) : route.view === "memory" ? (
        <MemoryView
          scopes={memoryQuery.data?.scopes ?? null}
          loading={memoryQuery.isLoading}
          error={memoryQuery.error ? (messageOf(memoryQuery.error) ?? "Unable to load the memory.") : null}
        />
      ) : isBoards ? (
        <BoardsView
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
          <header className={route.jobId ? "flex shrink-0 items-center justify-between max-md:hidden" : "flex shrink-0 items-center justify-between"}>
            <h1 className="text-2xl font-semibold tracking-tight">Jobs</h1>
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
            overview={attentionJobs.data ?? null}
            boardHref={boardHref}
            onNavigate={navigateView}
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
