export const TABS = ["transcript", "prompt", "result", "metadata"] as const;
export type DashboardTab = (typeof TABS)[number];

export const USAGE_DAYS = [1, 7, 30, 365] as const;
export type UsageDays = (typeof USAGE_DAYS)[number];

export type ConsoleRoute = {
  view: "console";
  jobId: string | null;
  filters: Record<string, string>;
  tab: DashboardTab;
};

export type UsageRoute = {
  view: "usage";
  days: UsageDays;
};

export type DashboardRoute = ConsoleRoute | UsageRoute;

const FILTER_KEYS = ["state", "project", "agent", "target", "q"];
const JOB_PATH = /^\/dashboard\/jobs\/([^/]+)\/?$/;
const USAGE_PATH = /^\/dashboard\/usage\/?$/;

export function readRoute(url = new URL(window.location.href)): DashboardRoute {
  if (USAGE_PATH.test(url.pathname)) {
    const rawDays = url.searchParams.get("days");
    const days = USAGE_DAYS.find((value) => String(value) === rawDays) ?? 7;
    return { view: "usage", days };
  }
  const jobId = url.pathname.match(JOB_PATH)?.[1];
  const filters: Record<string, string> = {};
  for (const key of FILTER_KEYS) {
    const value = url.searchParams.get(key);
    if (value) filters[key] = value;
  }
  const tab = url.searchParams.get("tab");
  return {
    view: "console",
    jobId: jobId ? decodeURIComponent(jobId) : null,
    filters,
    tab: TABS.find((t) => t === tab) ?? "transcript",
  };
}

export function jobPath(id: string): string {
  return `/dashboard/jobs/${encodeURIComponent(id)}`;
}

/** Returns the Usage view path; the default 7-day window is omitted. */
export function usagePath(days: UsageDays = 7): string {
  return days === 7 ? "/dashboard/usage" : `/dashboard/usage?days=${days}`;
}

/** Returns a copy of `url` with `tab` set; the default tab is omitted. */
export function tabUrl(url: URL, tab: DashboardTab): URL {
  const next = new URL(url);
  if (tab === "transcript") next.searchParams.delete("tab");
  else next.searchParams.set("tab", tab);
  return next;
}
