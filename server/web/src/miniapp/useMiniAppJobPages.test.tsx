import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DashboardApiError, type JobPage, type JobSummary } from "../api";
import { FALLBACK_POLL_MS } from "../hooks/queries";
import { deferred } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { useMiniAppJobPages } from "./useMiniAppJobPages";

const options: JobPage["options"] = { states: [], projects: [], agents: [], targets: [] };
const job = (id: string, state = "queued") => ({ id, state }) as JobSummary;
const page = (ids: string[], next_cursor: string | null = null): JobPage => ({
  jobs: ids.map((id) => job(id)),
  next_cursor,
  options,
});
const ids = (jobs: JobSummary[]) => jobs.map((item) => item.id);

const flush = async () => {
  await act(async () => {
    await Promise.resolve();
    await vi.advanceTimersByTimeAsync(0);
    await Promise.resolve();
  });
};

const tick = async (ms: number) => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
    await Promise.resolve();
    await vi.advanceTimersByTimeAsync(0);
    await Promise.resolve();
  });
};

const renderPages = <TProps, TResult>(render: (props: TProps) => TResult, hookOptions?: Parameters<typeof renderHook<TResult, TProps>>[1]) => {
  const queryClient = createTestQueryClient();
  return renderHook(render, {
    ...hookOptions,
    wrapper: createQueryWrapper(queryClient),
  });
};

describe("useMiniAppJobPages", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("refreshes only page 1 per poll interval regardless of how many pages are loaded", async () => {
    vi.useFakeTimers();
    let page1 = page(["j1", "j2"], "c2");
    const extraByCursor: Record<string, JobPage> = {
      c2: page(["j3", "j4"], "c3"),
      c3: page(["j5", "j6"], "c4"),
      c4: page(["j7", "j8"], "c5"),
      c5: page(["j9", "j10"], "c6"),
      c6: page(["j11"], null),
    };
    const load = vi.fn(async (filters: Record<string, string | undefined>) => {
      if (filters.cursor) return extraByCursor[filters.cursor];
      return page1;
    });

    const hook = renderPages(() => useMiniAppJobPages({}, load));
    await flush();
    expect(ids(hook.result.current.jobs)).toEqual(["j1", "j2"]);

    for (let step = 0; step < 4; step++) {
      await act(async () => {
        await hook.result.current.loadMore();
      });
    }
    expect(ids(hook.result.current.jobs)).toEqual(["j1", "j2", "j3", "j4", "j5", "j6", "j7", "j8", "j9", "j10"]);
    expect(hook.result.current.nextCursor).toBe("c6");
    expect(load).toHaveBeenCalledTimes(5);

    // Refresh page 1 with a new top job and an item promoted from page 2 (deduplicated).
    load.mockClear();
    page1 = { jobs: [job("j0", "running"), job("j3", "succeeded")], next_cursor: "c2-new", options };
    await tick(FALLBACK_POLL_MS);

    expect(load.mock.calls.length).toBeLessThanOrEqual(1);
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith({}, expect.any(AbortSignal));
    expect(ids(hook.result.current.jobs)).toEqual(["j0", "j3", "j4", "j5", "j6", "j7", "j8", "j9", "j10"]);
    expect(hook.result.current.jobs.find((item) => item.id === "j3")?.state).toBe("succeeded");
    expect(hook.result.current.nextCursor).toBe("c6");

    // Loading more after a page-1 refresh continues from the tail cursor.
    load.mockClear();
    await act(async () => {
      await hook.result.current.loadMore();
    });
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith({ cursor: "c6" }, expect.any(AbortSignal));
    expect(ids(hook.result.current.jobs)).toEqual(["j0", "j3", "j4", "j5", "j6", "j7", "j8", "j9", "j10", "j11"]);
    expect(hook.result.current.nextCursor).toBeNull();

    // Next interval still makes at most one request with 6 pages loaded.
    load.mockClear();
    await tick(FALLBACK_POLL_MS);
    expect(load.mock.calls.length).toBeLessThanOrEqual(1);
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith({}, expect.any(AbortSignal));

    hook.unmount();
  });

  it("resets loaded pages and discards stale load-more responses and errors when filters change", async () => {
    vi.useFakeTimers();
    const staleMore = deferred<JobPage>();
    const failedMore = deferred<JobPage>();
    const load = vi.fn((filters: Record<string, string | undefined>) => {
      if (filters.cursor === "c1") return staleMore.promise;
      if (filters.cursor === "f1-cur") return failedMore.promise;
      return Promise.resolve(filters.state === "failed" ? page(["f1"], "f1-cur") : page(["a1"], "c1"));
    });

    const hook = renderPages(({ filters }) => useMiniAppJobPages(filters, load), {
      initialProps: { filters: {} as Record<string, string> },
    });
    await flush();

    let stalePromise!: Promise<void>;
    act(() => {
      stalePromise = hook.result.current.loadMore();
    });
    expect(hook.result.current.loadingMore).toBe(true);

    hook.rerender({ filters: { state: "failed" } });
    await flush();
    expect(ids(hook.result.current.jobs)).toEqual(["f1"]);
    expect(hook.result.current.loadingMore).toBe(false);

    let currentPromise!: Promise<void>;
    act(() => {
      currentPromise = hook.result.current.loadMore();
    });
    expect(hook.result.current.loadingMore).toBe(true);

    await act(async () => {
      staleMore.reject(new Error("stale failure"));
      await stalePromise;
    });
    expect(hook.result.current.loadMoreError).toBeNull();
    expect(hook.result.current.loadingMore).toBe(true);

    await act(async () => {
      failedMore.resolve(page(["f2"], null));
      await currentPromise;
    });
    expect(ids(hook.result.current.jobs)).toEqual(["f1", "f2"]);
    expect(hook.result.current.loadingMore).toBe(false);
    hook.unmount();
  });

  it("formats load-more API errors without dropping existing jobs and ignores concurrent load-more calls", async () => {
    vi.useFakeTimers();
    const pendingPage = deferred<JobPage>();
    const load = vi.fn((filters: Record<string, string | undefined>) => {
      if (filters.cursor) return pendingPage.promise;
      return Promise.resolve(page(["a1"], "c1"));
    });

    const hook = renderPages(() => useMiniAppJobPages({}, load));
    await flush();

    act(() => {
      void hook.result.current.loadMore();
      void hook.result.current.loadMore();
    });
    expect(load.mock.calls.filter(([filters]) => filters.cursor)).toHaveLength(1);

    await act(async () => {
      pendingPage.reject(new DashboardApiError("Too many requests", 429, "rate_limited"));
    });
    await flush();
    expect(hook.result.current.loadMoreError).toMatch(/too many requests/i);
    expect(ids(hook.result.current.jobs)).toEqual(["a1"]);
    expect(hook.result.current.loadingMore).toBe(false);
    hook.unmount();
  });

  it("stops polling when disabled and keeps error retries bounded to the poll interval", async () => {
    vi.useFakeTimers();
    let fail = true;
    const load = vi.fn(async () => {
      if (fail) throw new DashboardApiError("Too many requests", 429, "rate_limited");
      return page(["a1"], null);
    });

    const hook = renderPages(({ enabled }) => useMiniAppJobPages({}, load, enabled), {
      initialProps: { enabled: true },
    });
    await flush();
    expect(load).toHaveBeenCalledTimes(1);

    // Must not spin at 5 s after a 429 error.
    await tick(10_000);
    expect(load).toHaveBeenCalledTimes(1);

    fail = false;
    await tick(FALLBACK_POLL_MS - 10_000);
    expect(load).toHaveBeenCalledTimes(2);
    expect(ids(hook.result.current.jobs)).toEqual(["a1"]);

    // Disabling stops background refreshes.
    load.mockClear();
    hook.rerender({ enabled: false });
    await tick(FALLBACK_POLL_MS * 2);
    expect(load).not.toHaveBeenCalled();
    hook.unmount();
  });
});
