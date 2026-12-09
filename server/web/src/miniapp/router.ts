import { STATS_DAYS, type StatsDays } from "../api";

export const MINIAPP_PREFIX = "/miniapp";

export type MiniAppScreen = "overview" | "jobs" | "usage" | "targets";

export type MiniAppRoute = {
  screen: MiniAppScreen;
  jobId: string | null;
  state: string;
  days: StatsDays;
};

const JOBS_LIST_PATH = /^\/miniapp\/jobs\/?$/;
const JOB_DETAIL_PATH = /^\/miniapp\/jobs\/([^/]+)\/?$/;
const USAGE_PATH = /^\/miniapp\/usage\/?$/;
const TARGETS_PATH = /^\/miniapp\/targets\/?$/;

function parseStatsDays(raw: string | null): StatsDays {
  if (!raw || !/^\d+$/.test(raw)) return 7;
  const value = Number(raw);
  return STATS_DAYS.find((d) => d === value) ?? 7;
}

function safeDecodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

export function readMiniAppRoute(url = new URL(window.location.href)): MiniAppRoute {
  if (TARGETS_PATH.test(url.pathname)) {
    return { screen: "targets", jobId: null, state: "", days: 7 };
  }
  if (USAGE_PATH.test(url.pathname)) {
    return { screen: "usage", jobId: null, state: "", days: parseStatsDays(url.searchParams.get("days")) };
  }
  const jobMatch = url.pathname.match(JOB_DETAIL_PATH);
  if (jobMatch) {
    return {
      screen: "jobs",
      jobId: safeDecodeSegment(jobMatch[1]),
      state: url.searchParams.get("state") ?? "",
      days: 7,
    };
  }
  if (JOBS_LIST_PATH.test(url.pathname)) {
    return {
      screen: "jobs",
      jobId: null,
      state: url.searchParams.get("state") ?? "",
      days: 7,
    };
  }
  return { screen: "overview", jobId: null, state: "", days: 7 };
}

export function miniAppOverviewPath(): string {
  return `${MINIAPP_PREFIX}/`;
}

export function miniAppJobsPath(state?: string): string {
  if (!state) return `${MINIAPP_PREFIX}/jobs`;
  return `${MINIAPP_PREFIX}/jobs?state=${encodeURIComponent(state)}`;
}

export function miniAppJobPath(jobId: string): string {
  return `${MINIAPP_PREFIX}/jobs/${encodeURIComponent(jobId)}`;
}

export function miniAppUsagePath(days?: StatsDays): string {
  if (days === undefined) return `${MINIAPP_PREFIX}/usage`;
  return `${MINIAPP_PREFIX}/usage?days=${days}`;
}

export function miniAppTargetsPath(): string {
  return `${MINIAPP_PREFIX}/targets`;
}
