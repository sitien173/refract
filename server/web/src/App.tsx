import { type MouseEvent, useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { DashboardApiError } from "./api";
import { JobActions } from "./components/JobActions";
import { QuotaStrip } from "./components/QuotaStrip";
import { useJobDetail, useQuotas } from "./hooks/queries";
import { useJobActions } from "./hooks/useJobActions";
import { useJobPages } from "./hooks/useJobPages";
import { useJobTranscript } from "./hooks/useJobTranscript";
import { useServerEvents } from "./hooks/useServerEvents";
import { type DashboardTab, jobPath, readRoute, tabUrl, type UsageDays, usagePath } from "./router";
import type { TranscriptRow } from "./transcript/reduce";
import { ConsoleView } from "./views/ConsoleView";
import { UsageView } from "./views/UsageView";

const CONSOLE_PATH = "/dashboard/";
const EMPTY_FILTERS: Record<string, string> = {};
const NO_ROWS: readonly TranscriptRow[] = [];

/** Runs a user-initiated update inside a View Transition when the browser supports it and motion is allowed. */
function withViewTransition(update: () => void) {
  const canAnimate = typeof document.startViewTransition === "function" && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (canAnimate) document.startViewTransition(() => flushSync(update));
  else update();
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

function navLinkClass(active: boolean): string {
  return active
    ? "inline-flex items-center justify-center rounded-md bg-secondary px-3 py-1.5 text-sm font-medium text-secondary-foreground transition-colors select-none motion-reduce:transition-none"
    : "inline-flex items-center justify-center rounded-md px-3 py-1.5 text-sm font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground select-none motion-reduce:transition-none";
}

function isPlainLeftClick(event: MouseEvent<HTMLAnchorElement>): boolean {
  return event.button === 0 && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey;
}

export function App() {
  const [route, setRoute] = useState(() => readRoute());
  const [announcement, setAnnouncement] = useState("");

  const isConsole = route.view === "console";
  const jobId = isConsole ? route.jobId : null;
  const filters = isConsole ? route.filters : EMPTY_FILTERS;
  const tab = isConsole ? route.tab : "transcript";

  const navigate = useCallback((path: string, { keepAnnouncement = false, replace = false } = {}) => {
    if (replace) history.replaceState({}, "", path);
    else history.pushState({}, "", path);
    setRoute(readRoute(new URL(location.href)));
    if (!keepAnnouncement) setAnnouncement("");
  }, []);

  const clearSelection = useCallback(() => {
    navigate(CONSOLE_PATH + location.search, { keepAnnouncement: true, replace: true });
    setAnnouncement("Job not found");
  }, [navigate]);

  const quotasQuery = useQuotas();
  const quotasError = messageOf(quotasQuery.error);

  const pages = useJobPages(filters, undefined, isConsole);

  const detailQuery = useJobDetail(jobId, { onNotFound: clearSelection });
  const detail = detailQuery.data?.id === jobId ? detailQuery.data : null;
  const detailError = detailQuery.error instanceof Error ? { status: (detailQuery.error as DashboardApiError).status, message: detailQuery.error.message } : null;

  const output = useJobTranscript(jobId);
  const outputCurrent = output.jobId === jobId;
  const outputRows = outputCurrent ? output.rows : NO_ROWS;

  useServerEvents();

  useEffect(() => {
    const onPopState = () => {
      setRoute(readRoute());
      setAnnouncement("");
    };
    addEventListener("popstate", onPopState);
    return () => removeEventListener("popstate", onPopState);
  }, []);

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

  const changeUsageDays = useCallback((days: UsageDays) => withViewTransition(() => navigate(usagePath(days), { replace: true })), [navigate]);

  const changeTab = useCallback((nextTab: DashboardTab) => {
    withViewTransition(() => {
      const url = tabUrl(new URL(location.href), nextTab);
      history.replaceState({}, "", url);
      setRoute(readRoute(url));
    });
  }, []);

  const followRetry = useCallback((id: string) => navigate(jobPath(id) + location.search, { keepAnnouncement: true }), [navigate]);

  const jobActions = useJobActions({
    jobId,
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
    <main className="mx-auto flex min-h-screen max-w-[1600px] flex-col gap-4 p-6">
      <header className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex flex-wrap items-center gap-4">
          <h1 className="text-2xl font-semibold tracking-tight">Refract dashboard</h1>
          <nav aria-label="Dashboard" className="flex items-center gap-1">
            <a
              href={CONSOLE_PATH}
              aria-current={isConsole ? "page" : undefined}
              onClick={(event) => {
                if (!isPlainLeftClick(event)) return;
                event.preventDefault();
                navigateView(CONSOLE_PATH);
              }}
              className={navLinkClass(isConsole)}
            >
              Console
            </a>
            <a
              href={usagePath()}
              aria-current={route.view === "usage" ? "page" : undefined}
              onClick={(event) => {
                if (!isPlainLeftClick(event)) return;
                event.preventDefault();
                navigateView(usagePath());
              }}
              className={navLinkClass(route.view === "usage")}
            >
              Usage
            </a>
          </nav>
        </div>
        <QuotaStrip quotas={quotasQuery.data ?? null} loading={quotasQuery.isPending} error={quotasError} />
      </header>
      {route.view === "usage" ? (
        <UsageView days={route.days} onDaysChange={changeUsageDays} quotas={quotasQuery.data ?? null} quotasLoading={quotasQuery.isPending} quotasError={quotasError} />
      ) : (
        <ConsoleView
          jobs={pages.jobs}
          selectedId={jobId}
          onSelect={selectJob}
          filters={filters}
          options={pages.options}
          onFilter={changeFilter}
          detail={detail}
          events={outputRows}
          stats={outputCurrent ? output.stats : null}
          tab={tab}
          onTabChange={changeTab}
          announcement={announcement}
          listLoading={pages.loading}
          listError={messageOf(pages.error)}
          detailLoading={detailQuery.isLoading}
          detailError={detailError}
          outputStatus={outputCurrent ? output.status : null}
          outputLoading={outputCurrent ? output.loading : Boolean(jobId)}
          outputError={outputCurrent ? messageOf(output.error) : null}
          nextCursor={pages.nextCursor}
          loadingMore={pages.loadingMore}
          onLoadMore={() => void pages.loadMore()}
          actions={
            <JobActions
              jobId={jobId ?? undefined}
              state={detail?.state}
              pendingQuestion={detail?.pending_question ?? null}
              busy={jobActions.busy}
              onCancel={jobActions.cancel}
              onRetry={jobActions.retry}
              onAnswer={jobActions.answer}
            />
          }
        />
      )}
    </main>
  );
}
