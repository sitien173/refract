export const TABS = ["transcript", "prompt", "result", "metadata", "attempts"] as const;
export type DashboardTab = (typeof TABS)[number];
export type DashboardView = "overview" | "console" | "boards" | "boards-index" | "memory";

export type DashboardRoute = {
  view: DashboardView;
  jobId: string | null;
  /** Set only on the boards view: the open board. */
  boardId?: string;
  filters: Record<string, string>;
  tab: DashboardTab;
};

const FILTER_KEYS = ["state", "project", "repo", "agent", "target", "q", "show_dismissed", "show_removed"] as const;
const CONSOLE_REDIRECT_KEYS = [...FILTER_KEYS, "cursor"] as const;
const OVERVIEW_PATH = /^\/dashboard\/?$/;
const JOBS_LIST_PATH = /^\/dashboard\/jobs\/?$/;
const JOB_PATH = /^\/dashboard\/jobs\/([^/]+)\/?$/;
const BOARDS_PATH = /^\/dashboard\/boards\/?$/;
const BOARD_PATH = /^\/dashboard\/boards\/([^/]+)\/?$/;
const MEMORY_PATH = /^\/dashboard\/memory\/?$/;
const DASHBOARD_PREFIX = /^\/dashboard(?:\/|$)/;

function hasConsoleRedirectParam(url: URL): boolean {
  return CONSOLE_REDIRECT_KEYS.some((key) => url.searchParams.has(key));
}

/** Returns the canonical path to replace the URL with when a redirect rule matches, or null. */
export function routeRedirect(url = new URL(window.location.href)): string | null {
  if (OVERVIEW_PATH.test(url.pathname)) {
    return hasConsoleRedirectParam(url) ? `/dashboard/jobs${url.search}${url.hash}` : null;
  }
  if ([JOBS_LIST_PATH, JOB_PATH, BOARDS_PATH, BOARD_PATH, MEMORY_PATH].some((path) => path.test(url.pathname))) {
    return null;
  }
  if (DASHBOARD_PREFIX.test(url.pathname)) {
    return "/dashboard/";
  }
  return null;
}

export function readRoute(url = new URL(window.location.href)): DashboardRoute {
  const boardMatch = url.pathname.match(BOARD_PATH);
  if (boardMatch?.[1]) {
    return { view: "boards", jobId: null, boardId: decodeURIComponent(boardMatch[1]), filters: {}, tab: "transcript" };
  }
  if (BOARDS_PATH.test(url.pathname)) {
    return { view: "boards-index", jobId: null, filters: {}, tab: "transcript" };
  }
  if (MEMORY_PATH.test(url.pathname)) {
    return { view: "memory", jobId: null, filters: {}, tab: "transcript" };
  }
  const jobMatch = url.pathname.match(JOB_PATH);
  const isConsole = JOBS_LIST_PATH.test(url.pathname) || jobMatch !== null || (OVERVIEW_PATH.test(url.pathname) && hasConsoleRedirectParam(url));
  if (!isConsole) {
    return { view: "overview", jobId: null, filters: {}, tab: "transcript" };
  }

  const filters: Record<string, string> = {};
  for (const key of FILTER_KEYS) {
    const value = url.searchParams.get(key);
    if (key === "show_dismissed" || key === "show_removed") {
      if (value === "1") filters[key] = "1";
    } else if (value) {
      filters[key] = value;
    }
  }
  const tab = url.searchParams.get("tab");
  return {
    view: "console",
    jobId: jobMatch?.[1] ? decodeURIComponent(jobMatch[1]) : null,
    filters,
    tab: TABS.find((t) => t === tab) ?? "transcript",
  };
}

export function jobPath(id: string): string {
  return `/dashboard/jobs/${encodeURIComponent(id)}`;
}

export function boardPath(id: string): string {
  return `/dashboard/boards/${encodeURIComponent(id)}`;
}

/** Returns a copy of `url` with `tab` set; the default tab is omitted. */
export function tabUrl(url: URL, tab: DashboardTab): URL {
  const next = new URL(url);
  if (tab === "transcript") next.searchParams.delete("tab");
  else next.searchParams.set("tab", tab);
  return next;
}
