import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DashboardApiError, type JobDetail, type Quotas, type Stats } from "../api";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { useJobDetail, useQuotas, useStats } from "./queries";

const sampleDetail = (id: string, state = "running"): JobDetail => ({
  id,
  state,
  project_id: null,
  project_root: null,
  agent: null,
  profile: null,
  target: null,
  session: null,
  from_job: "",
  failure_kind: null,
  created_at: "2026-11-07T00:00:00Z",
  updated_at: "2026-11-07T00:00:00Z",
  started_at: "2026-11-07T00:00:00Z",
  finished_at: null,
  prompt: "run job",
  result: {
    text: null,
    error: null,
    failure_kind: null,
    model: null,
    duration_ms: null,
    tokens: {},
  },
  pending_question: null,
});

const sampleQuotas: Quotas = {
  probing: true,
  providers: [
    {
      id: "claude",
      label: "Claude",
      status: "ok",
      stale: false,
      fetched_at: "2026-12-08T10:00:00+00:00",
      hint: null,
      windows: [
        {
          id: "five_hour",
          label: "5h",
          used_percent: 22,
          window_minutes: 300,
          resets_at: "2026-12-08T12:10:00+00:00",
        },
      ],
    },
  ],
};

const sampleStats = (days: number): Stats => ({
  days,
  work_delegated: {
    by_agent: { implement: { succeeded: 1 } },
    by_state: { succeeded: 1 },
    breakdown: [{ profile: "default", agent: "implement", target: "cc/opus", state: "succeeded", jobs: 1 }],
    worker_hours: 0.5,
    success_rate: 1,
    daily: { "2026-12-08": { succeeded: 1, failed: 0 } },
  },
  failover_saves: {
    skipped_targets: 0,
    retries: 0,
    attempts_by_reason: { initial: 1 },
    unknown_skipped_targets: 0,
    unknown_attempts: 0,
  },
  tokens: {
    by_backend: {
      claude: { input: 100, uncached_input: 60, output: 20, cache_read: 40, cache_write: 0, jobs: 1, cache_hit_ratio: 0.4 },
    },
    by_model: {
      opus: { input: 100, uncached_input: 60, output: 20, cache_read: 40, cache_write: 0, jobs: 1, cache_hit_ratio: 0.4 },
    },
    by_target: {
      "cc/opus": { input: 100, uncached_input: 60, output: 20, cache_read: 40, cache_write: 0, jobs: 1, cache_hit_ratio: 0.4 },
    },
  },
});

describe("queries hook", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("polls job detail at 30 s intervals while running", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockImplementation((id: string) => Promise.resolve(sampleDetail(id, "running")));

    renderHook(() => useJobDetail("job-1", { load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(load).toHaveBeenCalledTimes(3);
  });

  it("backs off to 5 s after an error", async () => {
    const queryClient = createTestQueryClient();
    let fail = true;
    const load = vi.fn().mockImplementation((id: string) => {
      if (fail) return Promise.reject(new DashboardApiError("Network failure", 500, "network_error"));
      return Promise.resolve(sampleDetail(id, "running"));
    });

    renderHook(() => useJobDetail("job-1", { load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);

    // After 1 s, it should not have retried yet due to 5 s backoff
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(load).toHaveBeenCalledTimes(1);

    // At 5 s, it should refetch
    fail = false;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000);
    });
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("stops polling once the job is terminal", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockImplementation((id: string) => Promise.resolve(sampleDetail(id, "succeeded")));

    renderHook(() => useJobDetail("job-1", { load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("clears selection on 404", async () => {
    const queryClient = createTestQueryClient();
    const onNotFound = vi.fn();
    const load = vi.fn().mockRejectedValue(new DashboardApiError("Job not found", 404, "unknown_job"));

    renderHook(() => useJobDetail("missing-job", { load, onNotFound }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(onNotFound).toHaveBeenCalledTimes(1);
  });

  it("fetches quotas under key ['quotas'] and refetches every 60 s without calling fetch", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockResolvedValue(sampleQuotas);

    const { result } = renderHook(() => useQuotas({ load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith(expect.any(AbortSignal));
    expect(result.current.data).toEqual(sampleQuotas);
    expect(queryClient.getQueryData(["quotas"])).toEqual(sampleQuotas);
    expect(fetchSpy).not.toHaveBeenCalled();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(59_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(load).toHaveBeenCalledTimes(3);
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("keys stats on days and negated timezone offset without calling fetch", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const tzSpy = vi.spyOn(Date.prototype, "getTimezoneOffset").mockReturnValue(-420);
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockImplementation((days: number) => Promise.resolve(sampleStats(days)));

    const { result, rerender } = renderHook(({ days }) => useStats(days, { load }), {
      initialProps: { days: 7 },
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith(7, 420, expect.any(AbortSignal));
    expect(result.current.data).toEqual(sampleStats(7));
    expect(queryClient.getQueryData(["stats", 7, 420])).toEqual(sampleStats(7));

    rerender({ days: 30 });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(2);
    expect(load).toHaveBeenLastCalledWith(30, 420, expect.any(AbortSignal));
    expect(queryClient.getQueryData(["stats", 30, 420])).toEqual(sampleStats(30));

    tzSpy.mockReturnValue(300);
    rerender({ days: 30 });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(3);
    expect(load).toHaveBeenLastCalledWith(30, -300, expect.any(AbortSignal));
    expect(queryClient.getQueryData(["stats", 30, -300])).toEqual(sampleStats(30));

    await act(async () => {
      await vi.advanceTimersByTimeAsync(120_000);
    });
    expect(load).toHaveBeenCalledTimes(3);
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("normalizes UTC timezone offset 0 instead of -0 in stats query key", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    vi.spyOn(Date.prototype, "getTimezoneOffset").mockReturnValue(0);
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockImplementation((days: number) => Promise.resolve(sampleStats(days)));

    renderHook(() => useStats(7, { load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(1);
    expect(Object.is(load.mock.calls[0][1], 0)).toBe(true);
    expect(queryClient.getQueryData(["stats", 7, 0])).toEqual(sampleStats(7));
    expect(fetchSpy).not.toHaveBeenCalled();
  });
});
