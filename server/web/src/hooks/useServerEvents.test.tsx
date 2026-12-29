import { useQuery } from "@tanstack/react-query";
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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

  it("invalidates the job, job list, and overview queries for a job event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "queued" }));
    expect(keys(invalidate)).toEqual([["attention"], ["boards"], ["job", "job-1"], ["jobs"], ["overview"]]);
    expect(keys(invalidate)).not.toContainEqual(["job", "job-2"]);
  });

  it("refreshes only the session-asks query for a session_question event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "session_question" }));
    expect(keys(invalidate)).toEqual([["session-asks"]]);
  });

  it.each(["question", "answer", "terminal", "running", "queued"])("refreshes the attention, board, and job queries for a job event of kind %s", (kind) => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind }));
    expect(keys(invalidate)).toEqual([["attention"], ["boards"], ["job", "job-1"], ["jobs"], ["overview"]]);
  });

  it("does not refresh the attention or board queries for a steps event", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "steps" }));
    expect(keys(invalidate)).toEqual([["job", "job-1"], ["jobs"], ["overview"]]);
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

  it("invalidates the job, job list, and overview queries for each terminal frame and never schedules a stats refresh", async () => {
    const { invalidate, source } = setup();
    for (const jobId of ["job-1", "job-2", "job-3"]) {
      act(() => source().emit({ job_id: jobId, kind: "terminal" }));
    }
    expect(keys(invalidate)).toEqual(["job-1", "job-2", "job-3"].flatMap((id) => [["attention"], ["boards"], ["job", id], ["jobs"], ["overview"]]));

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(keys(invalidate)).toHaveLength(15);
    expect(keys(invalidate)).not.toContainEqual(["stats"]);
  });

  it("invalidates every live query immediately on resync and nothing later", async () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "resync" }));
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"], ["attention"], ["boards"]]);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"], ["attention"], ["boards"]]);
  });

  it("invalidates only overview on progress events without invalidating job or jobs", () => {
    const { invalidate, source } = setup();
    act(() => source().emit({ job_id: "", kind: "progress" }));
    expect(keys(invalidate)).toEqual([["overview"]]);
  });

  it("invalidates overview on every non-terminal frame", () => {
    const { invalidate, source } = setup();
    for (const kind of ["steps", "queued", "running", "question", "answer"]) {
      invalidate.mockClear();
      act(() => source().emit({ job_id: "job-1", kind }));
      expect(keys(invalidate)).toContainEqual(["overview"]);
    }
  });

  it("invalidates nothing after unmount", async () => {
    const { hook, invalidate, source } = setup();
    act(() => source().emit({ job_id: "job-1", kind: "terminal" }));
    invalidate.mockClear();
    hook.unmount();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(invalidate).not.toHaveBeenCalled();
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
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"], ["attention"], ["boards"]]);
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
    expect(keys(invalidate)).toEqual([["job"], ["jobs"], ["overview"], ["session-asks"], ["attention"], ["boards"]]);
  });

  describe("while the first read of a job is in progress", () => {
    function setupFirstRead() {
      const replies: { resolve: (value: string) => void; reject: (error: Error) => void }[] = [];
      const read = vi.fn(() => new Promise<string>((resolve, reject) => replies.push({ resolve, reject })));
      const hook = renderHook(
        () => {
          useServerEvents(create);
          return useQuery({ queryKey: ["job", "job-1"], queryFn: read });
        },
        { wrapper: createQueryWrapper() },
      );
      const settle = (action: () => void) =>
        act(async () => {
          action();
          await vi.advanceTimersByTimeAsync(0);
        });
      return { hook, read, replies, settle, source: () => FakeSource.instances[FakeSource.instances.length - 1] };
    }

    it("reads the job again for an event, since the first reply can be older than the event", async () => {
      const { hook, read, replies, settle, source } = setupFirstRead();
      await settle(() => source().emit({ job_id: "job-1", kind: "question" }));
      expect(read).toHaveBeenCalledTimes(1);

      await settle(() => replies[0].resolve("no question"));
      expect(read).toHaveBeenCalledTimes(2);
      await settle(() => replies[1].resolve("question"));
      expect(hook.result.current.data).toBe("question");
      expect(read).toHaveBeenCalledTimes(2);
    });

    it("reads the job again when the stream opens", async () => {
      const { read, replies, settle, source } = setupFirstRead();
      await settle(() => source().onopen?.());
      await settle(() => replies[0].resolve("no question"));
      expect(read).toHaveBeenCalledTimes(2);
    });

    it("reads the job one more time for many events", async () => {
      const { read, replies, settle, source } = setupFirstRead();
      await settle(() => {
        for (const kind of ["running", "steps", "question"]) source().emit({ job_id: "job-1", kind });
      });
      await settle(() => replies[0].resolve("no question"));
      expect(read).toHaveBeenCalledTimes(2);
    });

    it("does not read again after a failed first read or after unmount", async () => {
      const failed = setupFirstRead();
      await failed.settle(() => failed.source().emit({ job_id: "job-1", kind: "question" }));
      await failed.settle(() => failed.replies[0].reject(new Error("offline")));
      expect(failed.read).toHaveBeenCalledTimes(1);

      const left = setupFirstRead();
      await left.settle(() => left.source().emit({ job_id: "job-1", kind: "question" }));
      left.hook.unmount();
      await left.settle(() => left.replies[0].resolve("no question"));
      expect(left.read).toHaveBeenCalledTimes(1);
    });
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
