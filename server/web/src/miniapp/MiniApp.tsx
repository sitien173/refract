import { useQuery } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useState } from "react";
import type { StatsDays } from "../api";
import { QUOTAS_POLL_MS, useJobDetail, useOverview, useStats, useTargets } from "../hooks/queries";
import { createMiniAppApi, createTelegramFetcher, type MiniAppApi } from "./fetcher";
import { MiniAppNav } from "./MiniAppNav";
import { type MiniAppScreen, miniAppJobPath, miniAppJobsPath, miniAppUsagePath, readMiniAppRoute } from "./router";
import { JobDetailScreen } from "./screens/JobDetailScreen";
import { JobsScreen } from "./screens/JobsScreen";
import { OverviewScreen } from "./screens/OverviewScreen";
import { TargetsScreen } from "./screens/TargetsScreen";
import { UsageScreen } from "./screens/UsageScreen";
import { getTelegramInitData, hasTelegramInitData } from "./telegram";
import { useMiniAppJobPages } from "./useMiniAppJobPages";

const LIVE_POLL_MS = 10_000;

const SCREEN_TITLES: Record<MiniAppScreen, string> = {
  overview: "Overview",
  jobs: "Jobs",
  usage: "Usage",
  targets: "Targets",
};

export type MiniAppProps = {
  initData?: string;
  api?: MiniAppApi;
  fetcher?: typeof fetch;
  onRender?: () => void;
};

type MiniAppShellProps = {
  initData: string;
  api?: MiniAppApi;
  fetcher?: typeof fetch;
};

function MiniAppShell({ initData, api, fetcher }: MiniAppShellProps) {
  const [route, setRoute] = useState(() => readMiniAppRoute());

  const resolvedApi = useMemo(() => {
    if (api) return api;
    const baseFetcher = fetcher ?? createTelegramFetcher(() => initData);
    return createMiniAppApi(baseFetcher);
  }, [api, fetcher, initData]);

  const navigate = useCallback((path: string, replace = false) => {
    if (replace) window.history.replaceState({}, "", path);
    else window.history.pushState({}, "", path);
    setRoute(readMiniAppRoute(new URL(window.location.href)));
  }, []);

  useEffect(() => {
    const onPopState = () => setRoute(readMiniAppRoute(new URL(window.location.href)));
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  const isOverview = route.screen === "overview";
  const isJobsList = route.screen === "jobs" && route.jobId === null;
  const isJobDetail = route.screen === "jobs" && route.jobId !== null;
  const isUsage = route.screen === "usage";
  const isTargets = route.screen === "targets";

  const overviewQuery = useOverview({ load: resolvedApi.getOverview, enabled: isOverview });
  const liveQuery = useQuery({
    queryKey: ["live"],
    queryFn: ({ signal }) => resolvedApi.getLive(signal),
    enabled: isOverview,
    refetchInterval: isOverview ? LIVE_POLL_MS : false,
  });

  const jobFilters = useMemo<Record<string, string>>(() => {
    const filters: Record<string, string> = {};
    if (route.state) filters.state = route.state;
    return filters;
  }, [route.state]);
  const pages = useMiniAppJobPages(jobFilters, resolvedApi.getJobs, isJobsList);

  const detailQuery = useJobDetail(isJobDetail ? route.jobId : null, { load: resolvedApi.getJob });
  const detail = detailQuery.data?.id === route.jobId ? detailQuery.data : null;

  const statsQuery = useStats(route.days, { load: resolvedApi.getStats, enabled: isUsage });
  const quotasQuery = useQuery({
    queryKey: ["quotas"],
    queryFn: ({ signal }) => resolvedApi.getQuotas(signal),
    enabled: isUsage,
    refetchInterval: isUsage ? QUOTAS_POLL_MS : false,
  });

  const targetsQuery = useTargets({ load: resolvedApi.getTargets, enabled: isTargets });

  const handleStateChange = useCallback(
    (state: string) => {
      navigate(miniAppJobsPath(state), true);
    },
    [navigate],
  );

  const handleSelectJob = useCallback(
    (jobId: string) => {
      const base = miniAppJobPath(jobId);
      const query = route.state ? `?state=${encodeURIComponent(route.state)}` : "";
      navigate(`${base}${query}`);
    },
    [navigate, route.state],
  );

  const handleBackToJobs = useCallback(() => {
    navigate(miniAppJobsPath(route.state));
  }, [navigate, route.state]);

  const handleDaysChange = useCallback(
    (days: StatsDays) => {
      navigate(miniAppUsagePath(days), true);
    },
    [navigate],
  );

  const title = isJobDetail ? "Job detail" : SCREEN_TITLES[route.screen];

  return (
    <div className="flex min-h-dvh flex-col bg-background text-foreground">
      <header className="miniapp-header sticky top-0 z-10 border-b border-border px-4 py-3">
        <div className="mx-auto flex max-w-xl items-center justify-between gap-2">
          <h1 className="text-lg font-semibold tracking-tight">{title}</h1>
          <span className="text-xs font-medium text-muted-foreground">Refract</span>
        </div>
      </header>

      <main className="mx-auto w-full max-w-xl flex-1 px-4 pt-4 pb-24">
        {isOverview && (
          <OverviewScreen
            overview={overviewQuery.data ?? null}
            overviewFetchedAt={overviewQuery.dataUpdatedAt || undefined}
            overviewLoading={overviewQuery.isLoading}
            overviewError={overviewQuery.error}
            live={liveQuery.data ?? null}
            liveLoading={liveQuery.isLoading}
            liveError={liveQuery.error}
            onNavigate={(path) => navigate(path)}
          />
        )}

        {isJobsList && (
          <JobsScreen
            jobs={pages.jobs}
            options={pages.options}
            stateFilter={route.state}
            loading={pages.loading}
            error={pages.error}
            nextCursor={pages.nextCursor}
            loadingMore={pages.loadingMore}
            loadMoreError={pages.loadMoreError}
            onStateChange={handleStateChange}
            onLoadMore={() => void pages.loadMore()}
            onSelectJob={handleSelectJob}
          />
        )}

        {isJobDetail && route.jobId && <JobDetailScreen jobId={route.jobId} detail={detail} loading={detailQuery.isLoading} error={detailQuery.error} onBack={handleBackToJobs} />}

        {isUsage && (
          <UsageScreen
            days={route.days}
            onDaysChange={handleDaysChange}
            stats={statsQuery.data ?? null}
            statsLoading={statsQuery.isLoading}
            statsError={statsQuery.error}
            quotas={quotasQuery.data ?? null}
            quotasLoading={quotasQuery.isLoading}
            quotasError={quotasQuery.error}
          />
        )}

        {isTargets && <TargetsScreen targets={targetsQuery.data ?? null} loading={targetsQuery.isLoading} error={targetsQuery.error} />}
      </main>

      <MiniAppNav current={route.screen} onNavigate={(path) => navigate(path)} />
    </div>
  );
}

export function MiniApp({ initData, api, fetcher, onRender }: MiniAppProps) {
  onRender?.();
  const resolvedInitData = initData ?? getTelegramInitData();

  if (!hasTelegramInitData(resolvedInitData)) {
    return (
      <main className="mx-auto flex min-h-dvh max-w-md flex-col items-center justify-center p-6 text-center">
        <section className="flex w-full flex-col gap-2 rounded-lg bg-card p-6 shadow-card">
          <h1 className="text-lg font-semibold tracking-tight text-foreground">Open in Telegram</h1>
          <p className="text-sm text-muted-foreground">This app must be opened from Telegram to authenticate and view Refract.</p>
        </section>
      </main>
    );
  }

  return <MiniAppShell initData={resolvedInitData} api={api} fetcher={fetcher} />;
}
