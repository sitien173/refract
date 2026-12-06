import { useQuery } from "@tanstack/react-query";
import { useEffect } from "react";
import {
  type CardDetailResponse,
  type CardsResponse,
  DashboardApiError,
  getCard,
  getCards,
  getJob,
  getJobs,
  isTerminalJobState,
  type JobDetail,
  type JobPage,
  type JobSummary,
} from "../api";

/** Fallback refetch interval; the server event stream triggers the real refreshes. */
export const FALLBACK_POLL_MS = 30_000;
const ERROR_POLL_MS = 5000;

export function useJobDetail(
  id: string | null,
  options?: {
    load?: (id: string, signal?: AbortSignal) => Promise<JobDetail>;
    onNotFound?: () => void;
  },
) {
  const load = options?.load ?? getJob;
  const onNotFound = options?.onNotFound;

  const query = useQuery({
    queryKey: ["job", id],
    queryFn: ({ signal }) => {
      if (!id) throw new Error("Job ID required");
      return load(id, signal);
    },
    enabled: Boolean(id),
    refetchInterval: (q) => {
      const data = q.state.data;
      if (data && isTerminalJobState(data.state)) {
        return false;
      }
      return q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS;
    },
  });

  useEffect(() => {
    if (query.error instanceof DashboardApiError && query.error.status === 404) {
      onNotFound?.();
    }
  }, [query.error, onNotFound]);

  return query;
}

export function useBoardCards(
  project?: string,
  options?: {
    load?: (project?: string, signal?: AbortSignal) => Promise<CardsResponse>;
    enabled?: boolean;
  },
) {
  const load = options?.load ?? getCards;
  const enabled = options?.enabled === true;

  return useQuery({
    queryKey: ["cards", project ?? ""],
    queryFn: ({ signal }) => load(project, signal),
    enabled,
    refetchInterval: (q) => (q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS),
  });
}

export function useCardDetail(
  cardId: string | null,
  options?: {
    load?: (id: string, signal?: AbortSignal) => Promise<CardDetailResponse>;
    onNotFound?: () => void;
  },
) {
  const load = options?.load ?? getCard;
  const onNotFound = options?.onNotFound;

  const query = useQuery({
    queryKey: ["card", cardId],
    queryFn: ({ signal }) => {
      if (!cardId) throw new Error("Card ID required");
      return load(cardId, signal);
    },
    enabled: Boolean(cardId),
    refetchInterval: (q) => (q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS),
  });

  useEffect(() => {
    if (query.error instanceof DashboardApiError && query.error.status === 404) {
      onNotFound?.();
    }
  }, [query.error, onNotFound]);

  return query;
}

export const LIVE_JOBS_QUERY_KEY = ["jobs", "live"] as const;
const LIVE_JOBS_LIMIT = "200";

export function isActiveJobState(state: string): boolean {
  return state === "queued" || state === "running";
}

function livePriority(job: JobSummary): number {
  if (job.has_pending_question) return 0;
  if (job.state === "running") return 1;
  return 2;
}

export function sortLiveJobs(jobs: readonly JobSummary[]): JobSummary[] {
  return jobs
    .filter((job) => isActiveJobState(job.state))
    .sort((a, b) => {
      const rankDiff = livePriority(a) - livePriority(b);
      if (rankDiff !== 0) return rankDiff;
      const timeA = Date.parse(a.created_at);
      const timeB = Date.parse(b.created_at);
      if (!Number.isNaN(timeA) && !Number.isNaN(timeB) && timeA !== timeB) {
        return timeB - timeA;
      }
      if (a.created_at !== b.created_at) {
        return b.created_at < a.created_at ? -1 : 1;
      }
      if (a.id !== b.id) {
        return b.id < a.id ? -1 : 1;
      }
      return 0;
    });
}

export function useLiveJobs(options?: { load?: (filters: Record<string, string | undefined>, signal?: AbortSignal) => Promise<JobPage>; enabled?: boolean }) {
  const load = options?.load ?? getJobs;
  const enabled = options?.enabled ?? true;

  return useQuery({
    queryKey: LIVE_JOBS_QUERY_KEY,
    queryFn: ({ signal }) => load({ active: "1", limit: LIVE_JOBS_LIMIT }, signal),
    enabled,
    refetchInterval: (q) => (q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS),
    select: (page: JobPage) => sortLiveJobs(page.jobs),
  });
}
