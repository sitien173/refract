import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { DashboardApiError, StatsDays } from "./api";
import { JobActions } from "./components/JobActions";
import { QuotaStrip } from "./components/QuotaStrip";
import { UpdateBanner } from "./components/UpdateBanner";
import { ViewNav } from "./components/ViewNav";
import { useJobDetail, useOverview, useQuotas, useRefreshQuotas, useStats, useTargets, useUpdate } from "./hooks/queries";
import { useJobActions } from "./hooks/useJobActions";
import { useJobPages } from "./hooks/useJobPages";
import { useJobTranscript } from "./hooks/useJobTranscript";
import { useServerEvents } from "./hooks/useServerEvents";
import { type DashboardTab, daysUrl, jobPath, readRoute, routeRedirect, tabUrl } from "./router";
import type { TranscriptRow } from "./transcript/reduce";
import { ConsoleView } from "./views/ConsoleView";
import { InsightsView } from "./views/InsightsView";
import { OverviewView } from "./views/OverviewView";
import { TargetsView } from "./views/TargetsView";
import { UsageView } from "./views/UsageView";

const CONSOLE_PATH = "/dashboard/jobs";
const NO_ROWS: readonly TranscriptRow[] = [];

/** Runs a user-initiated update inside a View Transition when the browser supports it and motion is allowed. */
function withViewTransition(update: () => void) {
  const canAnimate = typeof document.startViewTransition === "function" && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (canAnimate) document.startViewTransition(() => flushSync(update));
  else update();
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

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

  const isOverview = route.view === "overview";
  const isConsole = route.view === "console";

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

  const overviewQuery = useOverview({ enabled: isOverview });
  const overviewError = overviewQuery.error ? (messageOf(overviewQuery.error) ?? "Unable to load overview.") : null;

  const targetsQuery = useTargets({ enabled: route.view === "targets" || isOverview });
  const targets = targetsQuery.data?.targets ?? [];
  const config = targetsQuery.data?.config ?? null;
  const targetsError = targetsQuery.error ? (messageOf(targetsQuery.error) ?? "Unable to load targets.") : null;

  const overviewStatsQuery = useStats(7, { enabled: isOverview });
  const overviewStatsError = overviewStatsQuery.error ? (messageOf(overviewStatsQuery.error) ?? "Unable to load usage.") : null;

  const statsQuery = useStats(route.days, { enabled: route.view === "insights" });
  const statsError = statsQuery.error ? (messageOf(statsQuery.error) ?? "Unable to load insights.") : null;

  const detailQuery = useJobDetail(route.jobId, { onNotFound: clearSelection });
  const detail = detailQuery.data?.id === route.jobId ? detailQuery.data : null;
  const detailError = detailQuery.error instanceof Error ? { status: (detailQuery.error as DashboardApiError).status, message: detailQuery.error.message } : null;

  const output = useJobTranscript(route.jobId);
  const outputCurrent = output.jobId === route.jobId;
  const outputRows = outputCurrent ? output.rows : NO_ROWS;

  const connectionState = useServerEvents();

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

  const jobActions = useJobActions({
    jobId: route.jobId,
    announce: setAnnouncement,
    onRetried: followRetry,
  });

  const changeFilter = useCallback((key: string, value: string) => {
    const url = new URL(location.href);
    if (value) url.searchParams.set(key, value);
    else url.searchParams.delete(key);
    url.searchParams.delete("cursor");
    history.replaceState({}, "", url);
    setRoute(readRoute(url));
  }, []);

  return (
    <div className={isConsole ? "flex h-dvh flex-col overflow-y-auto [&>.view-nav-bar]:shrink-0" : "min-h-screen"}>
      <ViewNav
        current={route.view}
        connectionState={connectionState}
        onNavigate={navigateView}
        trailing={<QuotaStrip quotas={quotasQuery.data ?? null} loading={quotasQuery.isPending} error={quotasError} />}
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
          stats={overviewStatsQuery.data ?? null}
          statsLoading={overviewStatsQuery.isLoading}
          statsError={overviewStatsError}
          quotas={quotasQuery.data ?? null}
          quotasLoading={quotasQuery.isPending}
          quotasError={quotasError}
          onNavigate={navigateView}
        />
      ) : route.view === "targets" ? (
        <TargetsView targets={targets} config={config} loading={targetsQuery.isLoading} error={targetsError} onNavigate={navigateView} />
      ) : route.view === "insights" ? (
        <InsightsView stats={statsQuery.data ?? null} days={route.days} loading={statsQuery.isLoading} error={statsError} onDaysChange={changeDays} onNavigate={navigateView} />
      ) : route.view === "usage" ? (
        <UsageView
          quotas={quotasQuery.data ?? null}
          quotasLoading={quotasQuery.isPending}
          quotasError={quotasError}
          quotasRefreshing={refreshQuotasMutation.isPending}
          onRefreshQuotas={refreshQuotas}
          onNavigate={navigateView}
        />
      ) : (
        <main className="mx-auto flex w-full max-w-[1600px] flex-1 min-h-0 flex-col gap-3 px-6 py-4">
          <header className="flex shrink-0 items-center justify-between">
            <h1 className="text-2xl font-semibold tracking-tight">Refract dashboard</h1>
          </header>
          <ConsoleView
            jobs={pages.jobs}
            selectedId={route.jobId}
            onSelect={selectJob}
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
                pendingQuestion={detail?.pending_question ?? null}
                busy={jobActions.busy}
                onCancel={jobActions.cancel}
                onRetry={jobActions.retry}
                onAnswer={jobActions.answer}
              />
            }
          />
        </main>
      )}
    </div>
  );
}
