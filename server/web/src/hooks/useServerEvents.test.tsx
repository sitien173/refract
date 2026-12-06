import { useQuery } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DashboardApiError } from "../api";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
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

  it("invalidates the job, job list, and card queries for a job event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "terminal" }));
    expect(keys(invalidate)).toEqual(expect.arrayContaining([["job", "job-1"], ["jobs"], ["cards"], ["card"]]));
    expect(keys(invalidate)).not.toContainEqual(["job", "job-2"]);
  });

  it("invalidates every job query on a resync frame", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "resync" }));
    expect(keys(invalidate)).toEqual(expect.arrayContaining([["job"], ["jobs"], ["cards"], ["card"]]));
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
    expect(keys(invalidate)).toContainEqual(["jobs"]);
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

  it("refetches on the first open, since queries may have read before the stream opened", () => {
    const { invalidate, source } = setup();
    act(() => source().onopen?.());
    expect(keys(invalidate)).toEqual(expect.arrayContaining([["job"], ["jobs"], ["cards"], ["card"]]));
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
    renderHook(() => useServerEvents(), { wrapper: createQueryWrapper(queryClient) });
    expect(FakeSource.instances).toHaveLength(0);
  });

  it("refetches after an in-flight initial fetch settles when a job signal arrived mid-fetch", async () => {
    vi.useRealTimers();
    const queryClient = createTestQueryClient();
    let resolveInitial: ((value: { pending_question: string | null }) => void) | null = null;
    const load = vi
      .fn<() => Promise<{ pending_question: string | null }>>()
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveInitial = resolve;
          }),
      )
      .mockResolvedValueOnce({ pending_question: "Which branch?" });

    const { result } = renderHook(
      () => {
        useServerEvents(create);
        return useQuery({ queryKey: ["job", "job-1"], queryFn: () => load() });
      },
      { wrapper: createQueryWrapper(queryClient) },
    );

    await waitFor(() => expect(load).toHaveBeenCalledTimes(1));
    expect(result.current.data).toBeUndefined();

    // Multiple signals arrive while the initial fetch still has no cached data.
    act(() => {
      FakeSource.instances[0].emit({ job_id: "job-1", kind: "running" });
      FakeSource.instances[0].emit({ job_id: "job-1", kind: "question" });
    });

    await act(async () => {
      resolveInitial?.({ pending_question: null });
    });

    await waitFor(() => expect(result.current.data).toEqual({ pending_question: "Which branch?" }));
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("refetches after an in-flight initial fetch settles when onopen resync fired mid-fetch", async () => {
    vi.useRealTimers();
    const queryClient = createTestQueryClient();
    let resolveInitial: ((value: { pending_question: string | null }) => void) | null = null;
    const load = vi
      .fn<() => Promise<{ pending_question: string | null }>>()
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveInitial = resolve;
          }),
      )
      .mockResolvedValueOnce({ pending_question: "Opened before stream" });

    const { result } = renderHook(
      () => {
        useServerEvents(create);
        return useQuery({ queryKey: ["job", "job-2"], queryFn: () => load() });
      },
      { wrapper: createQueryWrapper(queryClient) },
    );

    await waitFor(() => expect(load).toHaveBeenCalledTimes(1));
    expect(result.current.data).toBeUndefined();

    act(() => FakeSource.instances[0].onopen?.());

    await act(async () => {
      resolveInitial?.({ pending_question: null });
    });

    await waitFor(() => expect(result.current.data).toEqual({ pending_question: "Opened before stream" }));
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("skips the deferred refetch after unmount or when the initial fetch returned 404", async () => {
    vi.useRealTimers();

    // Unmount case
    const queryClient1 = createTestQueryClient();
    let resolveInitial: ((value: { pending_question: string | null }) => void) | null = null;
    const load1 = vi.fn<() => Promise<{ pending_question: string | null }>>().mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveInitial = resolve;
        }),
    );

    const { unmount } = renderHook(
      () => {
        useServerEvents(create);
        return useQuery({ queryKey: ["job", "job-3"], queryFn: () => load1() });
      },
      { wrapper: createQueryWrapper(queryClient1) },
    );

    await waitFor(() => expect(load1).toHaveBeenCalledTimes(1));
    act(() => FakeSource.instances[0].emit({ job_id: "job-3", kind: "question" }));
    unmount();
    await act(async () => {
      resolveInitial?.({ pending_question: null });
      await Promise.resolve();
    });
    expect(load1).toHaveBeenCalledTimes(1);

    // 404 case
    FakeSource.instances = [];
    const queryClient2 = createTestQueryClient();
    let rejectInitial: ((error: Error) => void) | null = null;
    const load2 = vi.fn<() => Promise<{ pending_question: string | null }>>().mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectInitial = reject;
        }),
    );

    const { result } = renderHook(
      () => {
        useServerEvents(create);
        return useQuery({ queryKey: ["job", "missing"], queryFn: () => load2() });
      },
      { wrapper: createQueryWrapper(queryClient2) },
    );

    await waitFor(() => expect(load2).toHaveBeenCalledTimes(1));
    act(() => FakeSource.instances[0].onopen?.());
    await act(async () => {
      rejectInitial?.(new DashboardApiError("Job not found", 404, "unknown_job"));
      await Promise.resolve();
    });
    await waitFor(() => expect(result.current.isError).toBe(true));
    expect(load2).toHaveBeenCalledTimes(1);
  });
});
