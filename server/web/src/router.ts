import { STATS_DAYS, type StatsDays } from "./api";

export const TABS = ["transcript", "prompt", "result", "metadata", "attempts"] as const;
export type DashboardTab = (typeof TABS)[number];
export type DashboardView = "overview" | "console" | "insights" | "targets" | "usage";

export type DashboardRoute = {
  view: DashboardView;
  jobId: string | null;
  filters: Record<string, string>;
  tab: DashboardTab;
  days: StatsDays;
};

const FILTER_KEYS = ["state", "project", "repo", "agent", "target", "q"] as const;
const CONSOLE_REDIRECT_KEYS = [...FILTER_KEYS, "cursor"] as const;
const OVERVIEW_PATH = /^\/dashboard\/?$/;
const JOBS_LIST_PATH = /^\/dashboard\/jobs\/?$/;
const JOB_PATH = /^\/dashboard\/jobs\/([^/]+)\/?$/;
const INSIGHTS_PATH = /^\/dashboard\/insights\/?$/;
const TARGETS_PATH = /^\/dashboard\/targets\/?$/;
const USAGE_PATH = /^\/dashboard\/usage\/?$/;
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
  if (JOBS_LIST_PATH.test(url.pathname) || JOB_PATH.test(url.pathname) || INSIGHTS_PATH.test(url.pathname) || TARGETS_PATH.test(url.pathname) || USAGE_PATH.test(url.pathname)) {
    return null;
  }
  if (DASHBOARD_PREFIX.test(url.pathname)) {
    return "/dashboard/";
  }
  return null;
}

export function readRoute(url = new URL(window.location.href)): DashboardRoute {
  if (USAGE_PATH.test(url.pathname)) {
    return { view: "usage", jobId: null, filters: {}, tab: "transcript", days: 7 };
  }
  if (TARGETS_PATH.test(url.pathname)) {
    return { view: "targets", jobId: null, filters: {}, tab: "transcript", days: 7 };
  }
  if (INSIGHTS_PATH.test(url.pathname)) {
    return { view: "insights", jobId: null, filters: {}, tab: "transcript", days: parseStatsDays(url.searchParams.get("days")) };
  }
  const jobMatch = url.pathname.match(JOB_PATH);
  const isConsole = JOBS_LIST_PATH.test(url.pathname) || jobMatch !== null || (OVERVIEW_PATH.test(url.pathname) && hasConsoleRedirectParam(url));
  if (!isConsole) {
    return { view: "overview", jobId: null, filters: {}, tab: "transcript", days: 7 };
  }

  const filters: Record<string, string> = {};
  for (const key of FILTER_KEYS) {
    const value = url.searchParams.get(key);
    if (value) filters[key] = value;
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

/** Returns a copy of `url` with `tab` set; the default tab is omitted. */
export function tabUrl(url: URL, tab: DashboardTab): URL {
  const next = new URL(url);
  if (tab === "transcript") next.searchParams.delete("tab");
  else next.searchParams.set("tab", tab);
  return next;
}

/** Returns a copy of `url` with the Insights `days` query parameter set. */
export function daysUrl(url: URL, days: StatsDays): URL {
  const next = new URL(url);
  next.searchParams.set("days", String(days));
  return next;
}
