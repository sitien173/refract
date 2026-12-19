import { STATS_DAYS, type StatsDays } from "./api";

export const TABS = ["transcript", "prompt", "result", "metadata", "attempts"] as const;
export type DashboardTab = (typeof TABS)[number];
export type DashboardView = "overview" | "console" | "boards";

export type DashboardRoute = {
  view: DashboardView;
  jobId: string | null;
  /** Set only on the boards view: the open board, or null for the board list. */
  boardId?: string | null;
  filters: Record<string, string>;
  tab: DashboardTab;
  days: StatsDays;
};

const FILTER_KEYS = ["state", "project", "repo", "agent", "target", "q", "show_dismissed", "show_removed"] as const;
const CONSOLE_REDIRECT_KEYS = [...FILTER_KEYS, "cursor"] as const;
const OVERVIEW_PATH = /^\/dashboard\/?$/;
const JOBS_LIST_PATH = /^\/dashboard\/jobs\/?$/;
const JOB_PATH = /^\/dashboard\/jobs\/([^/]+)\/?$/;
const BOARDS_PATH = /^\/dashboard\/boards\/?$/;
const BOARD_PATH = /^\/dashboard\/boards\/([^/]+)\/?$/;
const DASHBOARD_PREFIX = /^\/dashboard(?:\/|$)/;

function parseStatsDays(raw: string | null): StatsDays {
  if (!raw || !/^\d+$/.test(raw)) return 7;
  const value = Number(raw);
  return STATS_DAYS.find((d) => d === value) ?? 7;
}

function hasConsoleRedirectParam(url: URL): boolean {
  return CONSOLE_REDIRECT_KEYS.some((key) => url.searchParams.has(key));
}

/** Returns the canonical path to replace the URL with when a redirect rule matches, or null. */
export function routeRedirect(url = new URL(window.location.href)): string | null {
  if (OVERVIEW_PATH.test(url.pathname)) {
    return hasConsoleRedirectParam(url) ? `/dashboard/jobs${url.search}${url.hash}` : null;
  }
  if (JOBS_LIST_PATH.test(url.pathname) || JOB_PATH.test(url.pathname) || BOARDS_PATH.test(url.pathname) || BOARD_PATH.test(url.pathname)) {
    return null;
  }
  if (DASHBOARD_PREFIX.test(url.pathname)) {
    return "/dashboard/";
  }
  return null;
}

export function readRoute(url = new URL(window.location.href)): DashboardRoute {
  const boardMatch = url.pathname.match(BOARD_PATH);
  if (boardMatch || BOARDS_PATH.test(url.pathname)) {
    const boardId = boardMatch?.[1] ? decodeURIComponent(boardMatch[1]) : null;
    return { view: "boards", jobId: null, boardId, filters: {}, tab: "transcript", days: 7 };
  }
  const jobMatch = url.pathname.match(JOB_PATH);
  const isConsole = JOBS_LIST_PATH.test(url.pathname) || jobMatch !== null || (OVERVIEW_PATH.test(url.pathname) && hasConsoleRedirectParam(url));
  if (!isConsole) {
    const days = OVERVIEW_PATH.test(url.pathname) ? parseStatsDays(url.searchParams.get("days")) : 7;
    return { view: "overview", jobId: null, filters: {}, tab: "transcript", days };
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
    days: 7,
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

/** Returns a copy of `url` with the Overview `days` query parameter set. */
export function daysUrl(url: URL, days: StatsDays): URL {
  const next = new URL(url);
  next.searchParams.set("days", String(days));
  return next;
}
