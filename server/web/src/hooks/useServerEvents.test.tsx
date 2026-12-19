import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { StatsDays, StatsResponse } from "../api";
import { deferred } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { useStats } from "./queries";
import { type EventSourceLike, useServerEvents } from "./useServerEvents";

class FakeSource implements EventSourceLike {
  static instances: FakeSource[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  readyState = 0;
  closed = false;
  constructor(public url: string) {
    FakeSource.instances.push(this);
  }
  close() {
    this.closed = true;
    this.readyState = 2;
  }
  emit(payload: unknown) {
    this.onmessage?.({ data: typeof payload === "string" ? payload : JSON.stringify(payload) });
  }
}

const create = (url: string) => new FakeSource(url);

function setup() {
  const queryClient = createTestQueryClient();
  const invalidate = vi.spyOn(queryClient, "invalidateQueries");
  const hook = renderHook(() => useServerEvents(create), { wrapper: createQueryWrapper(queryClient) });
  return { invalidate, hook, source: () => FakeSource.instances[FakeSource.instances.length - 1] };
}

const keys = (spy: { mock: { calls: unknown[][] } }) => spy.mock.calls.map((call) => (call[0] as { queryKey: unknown[] }).queryKey);

describe("useServerEvents", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    FakeSource.instances = [];
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("subscribes to the dashboard event stream", () => {
    setup();
    expect(FakeSource.instances.map((s) => s.url)).toEqual(["/dashboard/api/events"]);
  });

  it("invalidates the job, job list, and overview queries for a job event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "queued" }));
    expect(keys(invalidate)).toEqual([["job", "job-1"], ["jobs"], ["overview"]]);
    expect(keys(invalidate)).not.toContainEqual(["job", "job-2"]);
  });

  it("refreshes only the session-asks query for a session_question event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "session_question" }));
    expect(keys(invalidate)).toEqual([["session-asks"]]);
  });

  it("refreshes only the boards queries for a board event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "board" }));
    expect(keys(invalidate)).toEqual([["boards"]]);
  });

  it("refreshes the session-asks query on a resync frame", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "resync" }));
    expect(keys(invalidate)).toContainEqual(["session-asks"]);
  });

  it("debounces stats invalidation for 10 s after a burst of terminal frames without invalidating removed card or targets queries", async () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "terminal" }));
    expect(keys(invalidate)).toEqual([["job", "job-1"], ["jobs"], ["overview"]]);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(4_000);
    });
    act(() => source().emit({ job_id: "job-2", kind: "terminal" }));

    await act(async () => {
      await vi.advanceTimersByTimeAsync(4_000);
    });
    act(() => source().emit({ job_id: "job-3", kind: "terminal" }));

    await act(async () => {
      await vi.advanceTimersByTimeAsync(9_999);
    });
    expect(keys(invalidate)).not.toContainEqual(["stats"]);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(keys(invalidate).filter((k) => k[0] === "stats")).toEqual([["stats"]]);
    expect(keys(invalidate)).not.toContainEqual(["targets"]);
    expect(keys(invalidate)).not.toContainEqual(["cards"]);
  });

  it("invalidates job, job list, and overview queries immediately on resync and debounces stats invalidation by 10 s", async () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "resync" }));
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"]]);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(9_999);
    });
    expect(keys(invalidate)).not.toContainEqual(["stats"]);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"], ["stats"]]);
  });

  it("invalidates only overview on progress events without invalidating job, jobs, or stats", async () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "progress" }));
    expect(keys(invalidate)).toEqual([["overview"]]);
    expect(keys(invalidate)).not.toContainEqual(["job", ""]);
    expect(keys(invalidate)).not.toContainEqual(["jobs"]);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(keys(invalidate)).not.toContainEqual(["stats"]);
  });

  it("invalidates overview on every non-terminal frame while never invalidating stats", async () => {
    const { invalidate, source } = setup();
    for (const kind of ["steps", "queued", "running", "question", "answer"]) {
      invalidate.mockClear();
      act(() => source().emit({ job_id: "job-1", kind }));
      expect(keys(invalidate)).toContainEqual(["overview"]);
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(keys(invalidate)).not.toContainEqual(["stats"]);
  });

  it("clears a pending stats debounce timer on unmount", async () => {
    const { hook, invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "terminal" }));
    invalidate.mockClear();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    hook.unmount();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(keys(invalidate)).not.toContainEqual(["stats"]);
  });

  it("refetches useStats once after a burst of terminal frames, never on steps frames, and keeps old data visible while refetching", async () => {
    const queryClient = createTestQueryClient();
    const makeStats = (succeeded: number): StatsResponse => ({
      days: 7,
      work_delegated: { by_agent: {}, by_state: { succeeded }, breakdown: [], worker_hours: 1, success_rate: 1, daily: {} },
      failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
      tokens: {
        total: { input: 100, uncached_input: 100, output: 10, cache_read: 0, cache_write: 0, jobs: succeeded, cache_hit_ratio: 0 },
        by_backend: {},
        by_model: {},
        by_target: {},
      },
    });
    const refetchDeferred = deferred<StatsResponse>();
    const load = vi
      .fn<(days: StatsDays, tzOffsetMinutes: number, signal?: AbortSignal) => Promise<StatsResponse>>()
      .mockResolvedValueOnce(makeStats(1))
      .mockImplementationOnce(() => refetchDeferred.promise);

    const hook = renderHook(
      () => {
        useServerEvents(create);
        return useStats(7, { load, enabled: true });
      },
      { wrapper: createQueryWrapper(queryClient) },
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);
    expect(hook.result.current.data?.work_delegated.by_state.succeeded).toBe(1);

    const source = FakeSource.instances[FakeSource.instances.length - 1];
    // Non-terminal frames must never trigger a stats refetch
    for (const kind of ["steps", "queued", "running", "question", "answer"]) {
      act(() => source.emit({ job_id: "job-1", kind }));
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(load).toHaveBeenCalledTimes(1);

    // Burst of terminal frames triggers one refetch 10 s after the last terminal frame
    act(() => source.emit({ job_id: "job-1", kind: "terminal" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_000);
    });
    act(() => source.emit({ job_id: "job-2", kind: "terminal" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_000);
    });
    // A steps frame in between must not extend or trigger the debounce
    act(() => source.emit({ job_id: "job-3", kind: "steps" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);
    // Old data stays visible while refetch is in flight
    expect(hook.result.current.data?.work_delegated.by_state.succeeded).toBe(1);

    await act(async () => {
      refetchDeferred.resolve(makeStats(3));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(hook.result.current.data?.work_delegated.by_state.succeeded).toBe(3);
  });

  it("ignores frames that are not valid events", () => {
    const { invalidate, source } = setup();
    act(() => source().emit("not json"));
    act(() => source().emit({ job_id: 3 }));
    expect(invalidate).not.toHaveBeenCalled();
  });

  it("reopens a closed stream with backoff and resyncs once it is back", async () => {
    const { invalidate, source } = setup();
    const first = source();
    act(() => {
      first.readyState = 2;
      first.onerror?.();
    });
    expect(first.closed).toBe(true);
    expect(FakeSource.instances).toHaveLength(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(FakeSource.instances).toHaveLength(2);

    invalidate.mockClear();
    act(() => source().onopen?.());
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"]]);
  });

  it("leaves a connecting stream to the browser's own reconnect", async () => {
    const { source } = setup();
    const first = source();
    act(() => {
      first.readyState = 0;
      first.onerror?.();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(first.closed).toBe(false);
    expect(FakeSource.instances).toHaveLength(1);
  });

  it("refetches job and overview queries on the first open, since queries may have read before the stream opened", () => {
    const { invalidate, source } = setup();
    act(() => source().onopen?.());
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"]]);
  });

  it("closes the stream and cancels a pending reconnect on unmount", async () => {
    const { hook, source } = setup();
    const first = source();
    act(() => {
      first.readyState = 2;
      first.onerror?.();
    });
    hook.unmount();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(FakeSource.instances).toHaveLength(1);

    const other = setup();
    const live = other.source();
    other.hook.unmount();
    expect(live.closed).toBe(true);
  });

  it("does nothing where EventSource is unavailable", () => {
    const queryClient = createTestQueryClient();
    const hook = renderHook(() => useServerEvents(), { wrapper: createQueryWrapper(queryClient) });
    expect(FakeSource.instances).toHaveLength(0);
    expect(hook.result.current).toBe("reconnecting");
  });

  it("tracks connection state across initial connect, open, error, closed reconnect, and unmount close", async () => {
    const { hook, source } = setup();
    expect(hook.result.current).toBe("reconnecting");

    act(() => source().onopen?.());
    expect(hook.result.current).toBe("live");

    // Transient error while EventSource reconnects on its own
    const first = source();
    act(() => {
      first.readyState = 0;
      first.onerror?.();
    });
    expect(hook.result.current).toBe("reconnecting");

    act(() => first.onopen?.());
    expect(hook.result.current).toBe("live");

    // Closed stream triggers backoff reconnect
    act(() => {
      first.readyState = 2;
      first.onerror?.();
    });
    expect(first.closed).toBe(true);
    expect(hook.result.current).toBe("reconnecting");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(FakeSource.instances).toHaveLength(2);
    expect(hook.result.current).toBe("reconnecting");

    const second = source();
    act(() => second.onopen?.());
    expect(hook.result.current).toBe("live");

    // Closing on unmount closes the stream and ignores stale callbacks
    hook.unmount();
    expect(second.closed).toBe(true);
  });
});
