import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { z } from "zod";
import { DashboardApiError } from "../api";

const EVENTS_URL = "/dashboard/api/events";
const RECONNECT_MIN_MS = 1000;
const RECONNECT_MAX_MS = 30_000;
const CLOSED = 2;

const ServerEventSchema = z.object({ job_id: z.string(), kind: z.string() });

export type EventSourceLike = {
  onopen: (() => void) | null;
  onmessage: ((event: { data: string }) => void) | null;
  onerror: (() => void) | null;
  readonly readyState: number;
  close: () => void;
};

// The handlers only read `event.data`, so the narrower event type is safe.
const createEventSource = (url: string): EventSourceLike | null => (typeof EventSource === "undefined" ? null : (new EventSource(url) as unknown as EventSourceLike));

/**
 * Subscribes to the server's job signals and invalidates the matching queries. The signal only says
 * that something changed; the queries refetch the state. A `resync` frame means the server dropped
 * signals for this client, so every job query is refetched. The 30-second `refetchInterval` on each
 * query stays as the fallback while the stream is down.
 */
export function useServerEvents(create: (url: string) => EventSourceLike | null = createEventSource): void {
  const queryClient = useQueryClient();

  useEffect(() => {
    let source: EventSourceLike | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let delay = RECONNECT_MIN_MS;
    let stopped = false;

    const deferred = new Set<string>();

    const invalidate = (queryKey: readonly unknown[]) => {
      const initialPromises = new Map(
        queryClient
          .getQueryCache()
          .findAll({ queryKey, type: "active" })
          .filter((query) => query.state.fetchStatus === "fetching" && query.state.data === undefined && query.promise !== undefined)
          .map((query) => [query, query.promise] as const),
      );
      void queryClient.invalidateQueries({ queryKey });
      for (const [query, initialPromise] of initialPromises) {
        // TanStack Query reuses an in-flight initial fetch (`data === undefined`) even with
        // `cancelRefetch: true`, so schedule one follow-up invalidation once it settles.
        if (query.promise !== initialPromise || deferred.has(query.queryHash)) continue;
        deferred.add(query.queryHash);
        const exactKey = query.queryKey;
        const hash = query.queryHash;
        void queryClient.refetchQueries({ queryKey: exactKey, exact: true, type: "active" }, { cancelRefetch: false }).finally(() => {
          deferred.delete(hash);
          if (stopped || !query.isActive()) return;
          if (query.state.error instanceof DashboardApiError && query.state.error.status === 404) return;
          void queryClient.invalidateQueries({ queryKey: exactKey, exact: true });
        });
      }
    };

    const invalidateAll = () => {
      for (const queryKey of [["job"], ["jobs"], ["cards"], ["card"]]) {
        invalidate(queryKey);
      }
    };

    const onEvent = (raw: string) => {
      let json: unknown;
      try {
        json = JSON.parse(raw);
      } catch {
        return;
      }
      const parsed = ServerEventSchema.safeParse(json);
      if (!parsed.success) return;
      const { job_id, kind } = parsed.data;
      if (kind === "resync") {
        invalidateAll();
        return;
      }
      invalidate(["job", job_id]);
      invalidate(["jobs"]);
      invalidate(["cards"]);
      invalidate(["card"]);
    };

    const connect = () => {
      timer = null;
      const next = create(EVENTS_URL);
      if (!next) return;
      source = next;
      next.onopen = () => {
        delay = RECONNECT_MIN_MS;
        // Signals sent before the stream opened, at first load or while it was down, are lost, so refetch now.
        invalidateAll();
      };
      next.onmessage = (event) => onEvent(event.data);
      next.onerror = () => {
        // A connecting source reconnects on its own. A closed one gave up, so reopen it with backoff.
        if (next.readyState !== CLOSED || stopped) return;
        next.close();
        source = null;
        timer = setTimeout(connect, delay);
        delay = Math.min(delay * 2, RECONNECT_MAX_MS);
      };
    };

    connect();

    return () => {
      stopped = true;
      if (timer !== null) clearTimeout(timer);
      source?.close();
    };
  }, [queryClient, create]);
}
