import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { z } from "zod";

const EVENTS_URL = "/dashboard/api/events";
const RECONNECT_MIN_MS = 1000;
const RECONNECT_MAX_MS = 30_000;
export const STATS_DEBOUNCE_MS = 10_000;
const CLOSED = 2;

const ServerEventSchema = z.object({ job_id: z.string(), kind: z.string() });

export type ServerEventConnectionState = "live" | "reconnecting";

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
export function useServerEvents(create: (url: string) => EventSourceLike | null = createEventSource): ServerEventConnectionState {
  const queryClient = useQueryClient();
  const [connectionState, setConnectionState] = useState<ServerEventConnectionState>("reconnecting");

  useEffect(() => {
    let source: EventSourceLike | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let statsTimer: ReturnType<typeof setTimeout> | null = null;
    let delay = RECONNECT_MIN_MS;
    let stopped = false;

    setConnectionState("reconnecting");

    const invalidateAll = () => {
      for (const queryKey of [["job"], ["jobs"], ["overview"], ["session-asks"]]) {
        void queryClient.invalidateQueries({ queryKey });
      }
    };

    const scheduleStatsInvalidation = () => {
      if (stopped) return;
      if (statsTimer !== null) clearTimeout(statsTimer);
      statsTimer = setTimeout(() => {
        statsTimer = null;
        if (stopped) return;
        void queryClient.invalidateQueries({ queryKey: ["stats"] });
      }, STATS_DEBOUNCE_MS);
    };

    const onEvent = (raw: string) => {
      if (stopped) return;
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
        scheduleStatsInvalidation();
        return;
      }
      if (kind === "session_question") {
        void queryClient.invalidateQueries({ queryKey: ["session-asks"] });
        return;
      }
      if (kind === "board") {
        void queryClient.invalidateQueries({ queryKey: ["boards"] });
        return;
      }
      if (kind === "progress") {
        void queryClient.invalidateQueries({ queryKey: ["overview"] });
        return;
      }
      void queryClient.invalidateQueries({ queryKey: ["job", job_id] });
      void queryClient.invalidateQueries({ queryKey: ["jobs"] });
      void queryClient.invalidateQueries({ queryKey: ["overview"] });
      if (kind === "terminal") {
        scheduleStatsInvalidation();
      }
    };

    const connect = () => {
      timer = null;
      const next = create(EVENTS_URL);
      if (!next) {
        if (!stopped) setConnectionState("reconnecting");
        return;
      }
      source = next;
      next.onopen = () => {
        if (stopped) return;
        delay = RECONNECT_MIN_MS;
        setConnectionState("live");
        // Signals sent before the stream opened, at first load or while it was down, are lost, so refetch now.
        invalidateAll();
      };
      next.onmessage = (event) => onEvent(event.data);
      next.onerror = () => {
        if (stopped) return;
        setConnectionState("reconnecting");
        // A connecting source reconnects on its own. A closed one gave up, so reopen it with backoff.
        if (next.readyState !== CLOSED) return;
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
      if (statsTimer !== null) clearTimeout(statsTimer);
      source?.close();
    };
  }, [queryClient, create]);

  return connectionState;
}
