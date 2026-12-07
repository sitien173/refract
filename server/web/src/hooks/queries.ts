import { useQuery } from "@tanstack/react-query";
import { useEffect } from "react";
import { DashboardApiError, getJob, isTerminalJobState, type JobDetail } from "../api";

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
