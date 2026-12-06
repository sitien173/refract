export const TABS = ["transcript", "prompt", "result", "metadata"] as const;
export type DashboardTab = (typeof TABS)[number];

export type DashboardView = "live" | "jobs" | "board";

export type DashboardRoute = {
  view: DashboardView;
  jobId: string | null;
  cardId: string | null;
  filters: Record<string, string>;
  tab: DashboardTab;
};

export const LIVE_PATH = "/dashboard/";
export const JOBS_PATH = "/dashboard/jobs";
export const BOARD_PATH = "/dashboard/board";

const FILTER_KEYS = ["state", "project", "agent", "target", "q"] as const;
const JOB_PATH = /^\/dashboard\/jobs\/([^/]+)\/?$/;

const isRootPath = (pathname: string) => pathname === "/dashboard" || pathname === "/dashboard/";
const isJobsPath = (pathname: string) => pathname === "/dashboard/jobs" || pathname === "/dashboard/jobs/";
const isBoardPath = (pathname: string) => pathname === "/dashboard/board" || pathname === "/dashboard/board/";

function decodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

/** Returns the `/dashboard/jobs` target when a root URL carries job filter parameters. */
export function bookmarkRedirectPath(url: URL): string | null {
  if (!isRootPath(url.pathname)) return null;
  if (!FILTER_KEYS.some((key) => url.searchParams.has(key))) return null;
  return `${JOBS_PATH}${url.search}${url.hash}`;
}

/** Rewrites a filtered `/dashboard/` bookmark to `/dashboard/jobs` in place via `history.replaceState`. */
export function applyBookmarkRule(url = new URL(window.location.href), historyApi: Pick<History, "replaceState"> = window.history): URL {
  const target = bookmarkRedirectPath(url);
  if (!target) return url;
  historyApi.replaceState({}, "", target);
  return new URL(target, url.origin);
}

export function readRoute(url = new URL(window.location.href)): DashboardRoute {
  const filters: Record<string, string> = {};
  for (const key of FILTER_KEYS) {
    const value = url.searchParams.get(key);
    if (value) filters[key] = value;
  }
  const tabParam = url.searchParams.get("tab");
  const tab = TABS.find((t) => t === tabParam) ?? "transcript";

  if (isBoardPath(url.pathname)) {
    const cardParam = url.searchParams.get("card");
    return {
      view: "board",
      jobId: null,
      cardId: cardParam || null,
      filters,
      tab,
    };
  }

  const jobMatch = url.pathname.match(JOB_PATH)?.[1];
  if (jobMatch) {
    return {
      view: "jobs",
      jobId: decodeSegment(jobMatch),
      cardId: null,
      filters,
      tab,
    };
  }

  if (isJobsPath(url.pathname)) {
    return {
      view: "jobs",
      jobId: url.searchParams.get("job") || null,
      cardId: null,
      filters,
      tab,
    };
  }

  const rootJobParam = isRootPath(url.pathname) ? url.searchParams.get("job") : null;
  return {
    view: "live",
    jobId: rootJobParam || null,
    cardId: null,
    filters,
    tab,
  };
}

export function jobPath(id: string): string {
  return `${JOBS_PATH}/${encodeURIComponent(id)}`;
}

/** Returns a copy of `url` with `tab` set; the default tab is omitted. */
export function tabUrl(url: URL, tab: DashboardTab): URL {
  const next = new URL(url);
  if (tab === "transcript") next.searchParams.delete("tab");
  else next.searchParams.set("tab", tab);
  return next;
}
