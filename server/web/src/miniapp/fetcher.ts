import {
  getJob,
  getJobs,
  getLive,
  getOverview,
  getQuotas,
  getStats,
  getTargets,
  type JobDetail,
  type JobPage,
  type Live,
  type Overview,
  type Quotas,
  type StatsDays,
  type StatsResponse,
  type TargetsResponse,
} from "../api";
import { getTelegramInitData } from "./telegram";

export const TELEGRAM_INIT_DATA_HEADER = "X-Telegram-Init-Data";

export type MiniAppApi = {
  getOverview: (signal?: AbortSignal) => Promise<Overview>;
  getLive: (signal?: AbortSignal) => Promise<Live>;
  getJobs: (filters?: Record<string, string | undefined>, signal?: AbortSignal) => Promise<JobPage>;
  getJob: (id: string, signal?: AbortSignal) => Promise<JobDetail>;
  getStats: (days: StatsDays, tzOffsetMinutes: number, signal?: AbortSignal) => Promise<StatsResponse>;
  getQuotas: (signal?: AbortSignal) => Promise<Quotas>;
  getTargets: (signal?: AbortSignal) => Promise<TargetsResponse>;
};

export function createTelegramFetcher(getInitData: () => string = () => getTelegramInitData(), baseFetch: typeof fetch = fetch): typeof fetch {
  return (input, init) => {
    const headers = new Headers(init?.headers);
    headers.set(TELEGRAM_INIT_DATA_HEADER, getInitData());
    return baseFetch(input, { ...init, headers });
  };
}

export function createMiniAppApi(fetcher: typeof fetch): MiniAppApi {
  return {
    getOverview: (signal) => getOverview({ fetcher, signal }),
    getLive: (signal) => getLive({ fetcher, signal }),
    getJobs: (filters = {}, signal) => getJobs(filters, { fetcher, signal }),
    getJob: (id, signal) => getJob(id, { fetcher, signal }),
    getStats: (days, tzOffsetMinutes, signal) => getStats(days, tzOffsetMinutes, { fetcher, signal }),
    getQuotas: (signal) => getQuotas({ fetcher, signal }),
    getTargets: (signal) => getTargets({ fetcher, signal }),
  };
}
