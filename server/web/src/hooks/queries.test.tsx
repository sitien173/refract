import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  type BoardDetail,
  type BoardDiff,
  type BoardsResponse,
  DashboardApiError,
  type JobDetail,
  type Overview,
  type Quotas,
  type StatsDays,
  type StatsResponse,
  type TargetsResponse,
} from "../api";
import { deferred } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import {
  FALLBACK_POLL_MS,
  useAnswerSessionAsk,
  useBoard,
  useBoardDiff,
  useBoards,
  useCloseProgress,
  useJobDetail,
  useLogin,
  useLoginRequired,
  useLogout,
  useOverview,
  useQuotas,
  useRefreshQuotas,
  useSession,
  useSessionAsks,
  useStats,
  useTargets,
} from "./queries";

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

  it("fetches quotas under key ['quotas'] and refetches every 300 s by default without calling fetch", async () => {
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
      await vi.advanceTimersByTimeAsync(299_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300_000);
    });
    expect(load).toHaveBeenCalledTimes(3);
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("refetches quotas at the server's poll_interval_s", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockResolvedValue({ ...sampleQuotas, poll_interval_s: 60 });

    renderHook(() => useQuotas({ load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(59_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("cancels an in-flight ['quotas'] fetch so its older result cannot overwrite a forced refresh", async () => {
    const queryClient = createTestQueryClient();
    const olderQuotas: Quotas = { ...sampleQuotas, providers: [{ ...sampleQuotas.providers[0], fetched_at: "2026-12-08T10:00:00+00:00" }] };
    const refreshedQuotas: Quotas = { ...sampleQuotas, providers: [{ ...sampleQuotas.providers[0], fetched_at: "2026-12-08T10:05:00+00:00" }] };
    const background = deferred<Quotas>();
    const backgroundFetch = queryClient.query({ queryKey: ["quotas"], queryFn: () => background.promise }).catch(() => undefined);
    const load = vi.fn().mockResolvedValue(refreshedQuotas);

    const { result } = renderHook(() => useRefreshQuotas({ load }), {
      wrapper: createQueryWrapper(queryClient),
    });
    await act(async () => {
      await result.current.mutateAsync();
    });
    await act(async () => {
      background.resolve(olderQuotas);
      await backgroundFetch;
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(queryClient.getQueryData(["quotas"])).toEqual(refreshedQuotas);
  });

  it("refreshes quotas with refresh=1 and writes the result into the ['quotas'] cache", async () => {
    const queryClient = createTestQueryClient();
    queryClient.setQueryData(["quotas"], sampleQuotas);

    const refreshedQuotas: Quotas = {
      probing: true,
      providers: [
        {
          ...sampleQuotas.providers[0],
          fetched_at: "2026-12-08T10:05:00+00:00",
          windows: [{ ...sampleQuotas.providers[0].windows[0], used_percent: 40 }],
        },
      ],
    };

    const pending = deferred<Quotas>();
    const load = vi
      .fn()
      .mockReturnValueOnce(pending.promise)
      .mockRejectedValueOnce(new DashboardApiError("Probe failed", 503, "http_error"));

    const { result } = renderHook(() => useRefreshQuotas({ load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    act(() => {
      result.current.mutate();
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith({ refresh: true });
    expect(result.current.isPending).toBe(true);

    await act(async () => {
      pending.resolve(refreshedQuotas);
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.isPending).toBe(false);
    expect(result.current.error).toBeNull();
    expect(queryClient.getQueryData(["quotas"])).toEqual(refreshedQuotas);

    act(() => {
      result.current.mutate();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.isPending).toBe(false);
    expect(result.current.error).toBeInstanceOf(DashboardApiError);
    expect(queryClient.getQueryData(["quotas"])).toEqual(refreshedQuotas);
  });

  it("fetches targets, polls every 15 s only while enabled, and keeps last good data on refresh error", async () => {
    const queryClient = createTestQueryClient();
    const targetsData: TargetsResponse = {
      targets: [
        {
          id: "t1",
          model: "m1",
          backend: "claude",
          max_concurrency: 2,
          active: 0,
          healthy: true,
          circuit_open_until: "",
          breaker_state: "closed",
          cooldown_s: 0,
          probing: false,
        },
      ],
      config: {
        attempted_at: "",
        successful_at: "",
        source_path: "/etc/refract.toml",
        modification_time: "",
        revision: "r1",
        valid: true,
        latest_error: "",
        last_known_good_revision: "r1",
      },
    };
    let fail = false;
    const load = vi.fn().mockImplementation(() => {
      if (fail) return Promise.reject(new DashboardApiError("Targets offline", 500, "http_error"));
      return Promise.resolve(targetsData);
    });

    const hook = renderHook(({ enabled }: { enabled: boolean }) => useTargets({ load, enabled }), {
      initialProps: { enabled: false },
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(load).not.toHaveBeenCalled();

    hook.rerender({ enabled: true });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);
    expect(hook.result.current.data).toEqual(targetsData);
    expect(hook.result.current.error).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(14_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    fail = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);
    expect(hook.result.current.data).toEqual(targetsData);
    expect(hook.result.current.error).toBeInstanceOf(DashboardApiError);

    // Turning enabled back off stops polling immediately
    hook.rerender({ enabled: false });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("fetches stats with the negated browser timezone offset, refetches on reopen, and does not poll", async () => {
    const queryClient = createTestQueryClient();
    const statsFor = (days: StatsDays): StatsResponse => ({
      days,
      work_delegated: { by_agent: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
      failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
      tokens: {
        total: { input: 0, uncached_input: 0, output: 0, cache_read: 0, cache_write: 0, jobs: 0, cache_hit_ratio: 0 },
        by_backend: {},
        by_model: {},
        by_target: {},
      },
    });
    const load = vi.fn().mockImplementation((days: StatsDays) => Promise.resolve(statsFor(days)));
    const tzSpy = vi.spyOn(Date.prototype, "getTimezoneOffset");

    try {
      // UTC-5 (getTimezoneOffset() === 300) -> server expects tz_offset_minutes = -300
      tzSpy.mockReturnValue(300);
      const hook = renderHook(({ days, enabled }: { days: StatsDays; enabled: boolean }) => useStats(days, { load, enabled }), {
        initialProps: { days: 7 as StatsDays, enabled: false },
        wrapper: createQueryWrapper(queryClient),
      });

      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(load).not.toHaveBeenCalled();

      hook.rerender({ days: 7, enabled: true });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(load).toHaveBeenCalledTimes(1);
      expect(load).toHaveBeenLastCalledWith(7, -300, expect.any(AbortSignal));
      expect(hook.result.current.data).toEqual(statsFor(7));

      // Stats should not poll on an interval
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000);
      });
      expect(load).toHaveBeenCalledTimes(1);

      // Reopening the view with the same window and timezone refetches stats
      hook.rerender({ days: 7, enabled: false });
      hook.rerender({ days: 7, enabled: true });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(load).toHaveBeenCalledTimes(2);
      expect(load).toHaveBeenLastCalledWith(7, -300, expect.any(AbortSignal));

      // Also verify UTC+7 (-420 -> +420) and UTC (0 -> +0, not -0)
      tzSpy.mockReturnValue(-420);
      hook.rerender({ days: 7, enabled: true });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(load).toHaveBeenCalledTimes(3);
      expect(load).toHaveBeenLastCalledWith(7, 420, expect.any(AbortSignal));

      tzSpy.mockReturnValue(0);
      hook.rerender({ days: 1, enabled: true });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(Object.is(load.mock.calls[3][1], 0)).toBe(true);
    } finally {
      tzSpy.mockRestore();
    }
  });

  it("keeps the previous window data visible while a slower stats refetch runs", async () => {
    const queryClient = createTestQueryClient();
    const makeStats = (days: StatsDays, workerHours: number): StatsResponse => ({
      days,
      work_delegated: { by_agent: {}, by_state: { succeeded: days }, breakdown: [], worker_hours: workerHours, success_rate: 1, daily: {} },
      failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
      tokens: {
        total: { input: 100, uncached_input: 100, output: 10, cache_read: 0, cache_write: 0, jobs: 1, cache_hit_ratio: 0 },
        by_backend: {},
        by_model: {},
        by_target: {},
      },
    });
    const slow365 = deferred<StatsResponse>();
    const load = vi.fn().mockImplementation((days: StatsDays) => (days === 365 ? slow365.promise : Promise.resolve(makeStats(days, 1.5))));

    const hook = renderHook(({ days }: { days: StatsDays }) => useStats(days, { load, enabled: true }), {
      initialProps: { days: 7 as StatsDays },
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(hook.result.current.data?.days).toBe(7);

    // Switching to 365 days keeps the 7-day data visible while the 365-day request is pending
    hook.rerender({ days: 365 });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(hook.result.current.data?.days).toBe(7);
    expect(hook.result.current.isLoading).toBe(false);
    expect(hook.result.current.isFetching).toBe(true);

    await act(async () => {
      slow365.resolve(makeStats(365, 9.25));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(hook.result.current.data?.days).toBe(365);
    expect(hook.result.current.data?.work_delegated.worker_hours).toBe(9.25);
  });

  it("fetches overview, polls every 30 s only while enabled, and keeps last good data on refresh error", async () => {
    const queryClient = createTestQueryClient();
    const overviewData: Overview = {
      now: "2026-12-08T10:00:00Z",
      counts: { running: 1, queued: 0 },
      active: [],
      recent_failures: { since: "2026-12-07T10:00:00Z", count: 0, jobs: [] },
    };
    let fail = false;
    const load = vi.fn().mockImplementation(() => {
      if (fail) return Promise.reject(new DashboardApiError("Overview offline", 500, "http_error"));
      return Promise.resolve(overviewData);
    });

    const hook = renderHook(({ enabled }: { enabled: boolean }) => useOverview({ load, enabled }), {
      initialProps: { enabled: false },
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(load).not.toHaveBeenCalled();

    hook.rerender({ enabled: true });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);
    expect(hook.result.current.data).toEqual(overviewData);
    expect(hook.result.current.error).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    fail = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);
    expect(hook.result.current.data).toEqual(overviewData);
    expect(hook.result.current.error).toBeInstanceOf(DashboardApiError);

    hook.rerender({ enabled: false });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(load).toHaveBeenCalledTimes(2);
  });
});

describe("useCloseProgress", () => {
  it("closes with repo_root and updated_at, then invalidates the overview query", async () => {
    const queryClient = createTestQueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const close = vi.fn().mockResolvedValue({ closed: true });
    const { result } = renderHook(() => useCloseProgress({ close }), { wrapper: createQueryWrapper(queryClient) });

    await act(async () => {
      await result.current.mutateAsync({ repo_root: "/work/a", updated_at: "2026-12-15T00:00:00+00:00" });
    });

    expect(close).toHaveBeenCalledWith("/work/a", "2026-12-15T00:00:00+00:00");
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["overview"] });
  });
});

describe("useSessionAsks", () => {
  const sample = { items: [] };

  it("loads session asks under the session-asks key and polls only while enabled", async () => {
    vi.useFakeTimers();
    try {
      const queryClient = createTestQueryClient();
      const load = vi.fn().mockResolvedValue(sample);
      const hook = renderHook(({ enabled }: { enabled: boolean }) => useSessionAsks({ load, enabled }), {
        initialProps: { enabled: false },
        wrapper: createQueryWrapper(queryClient),
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(FALLBACK_POLL_MS * 2);
      });
      expect(load).not.toHaveBeenCalled();

      hook.rerender({ enabled: true });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(load).toHaveBeenCalledTimes(1);
      expect(queryClient.getQueryData(["session-asks"])).toEqual(sample);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(FALLBACK_POLL_MS);
      });
      expect(load).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("useAnswerSessionAsk", () => {
  it("posts the answer and then invalidates the session-asks query", async () => {
    const queryClient = createTestQueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const answer = vi.fn().mockResolvedValue({ state: "answered" });
    const { result } = renderHook(() => useAnswerSessionAsk({ answer }), { wrapper: createQueryWrapper(queryClient) });

    await act(async () => {
      await result.current.mutateAsync({ id: "ask-1", body: { reply: "yes" } });
    });

    expect(answer).toHaveBeenCalledWith("ask-1", { reply: "yes" });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["session-asks"] });
  });

  it("invalidates the session-asks query when the server answers 409, so the closed card disappears", async () => {
    const queryClient = createTestQueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const answer = vi.fn().mockRejectedValue(new DashboardApiError("Session ask is closed", 409, "ask_closed"));
    const { result } = renderHook(() => useAnswerSessionAsk({ answer }), { wrapper: createQueryWrapper(queryClient) });

    await act(async () => {
      await expect(result.current.mutateAsync({ id: "ask-1", body: { reply: "yes" } })).rejects.toMatchObject({ status: 409 });
    });

    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["session-asks"] });
  });
});

describe("board queries", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("loads the board list, one board, and a diff under their own keys", async () => {
    const queryClient = createTestQueryClient();
    const wrapper = createQueryWrapper(queryClient);
    const boards: BoardsResponse = { boards: [] };
    const detail = { board: { id: "b1" }, checkpoints: [], posts: [], next_after: 0 } as unknown as BoardDetail;
    const diff: BoardDiff = { changed: [], patch: "", truncated: false };
    const loadBoards = vi.fn().mockResolvedValue(boards);
    const loadBoard = vi.fn().mockResolvedValue(detail);
    const loadDiff = vi.fn().mockResolvedValue(diff);

    const list = renderHook(() => useBoards({ load: loadBoards }), { wrapper });
    const board = renderHook(() => useBoard("b1", { load: loadBoard }), { wrapper });
    const changes = renderHook(() => useBoardDiff("b1", { base: "c1", target: "c2" }, { load: loadDiff }), { wrapper });

    await waitFor(() => expect(changes.result.current.data).toEqual(diff));
    await waitFor(() => expect(list.result.current.data).toEqual(boards));
    await waitFor(() => expect(board.result.current.data).toEqual(detail));
    expect(loadBoard).toHaveBeenCalledWith("b1", expect.any(AbortSignal));
    expect(loadDiff).toHaveBeenCalledWith("b1", "c1", "c2", expect.any(AbortSignal));
    expect(queryClient.getQueryData(["boards"])).toEqual(boards);
    expect(queryClient.getQueryData(["boards", "b1"])).toEqual(detail);
    expect(queryClient.getQueryData(["board-diff", "b1", "c1", "c2"])).toEqual(diff);
  });

  it("does not load a board without an ID, a diff without a range, or a disabled list", async () => {
    const wrapper = createQueryWrapper(createTestQueryClient());
    const loadBoards = vi.fn();
    const loadBoard = vi.fn();
    const loadDiff = vi.fn();
    renderHook(() => useBoards({ load: loadBoards, enabled: false }), { wrapper });
    renderHook(() => useBoard(null, { load: loadBoard }), { wrapper });
    renderHook(() => useBoardDiff("b1", null, { load: loadDiff }), { wrapper });
    await act(async () => {
      await Promise.resolve();
    });
    expect(loadBoards).not.toHaveBeenCalled();
    expect(loadBoard).not.toHaveBeenCalled();
    expect(loadDiff).not.toHaveBeenCalled();
  });
});

describe("session hooks", () => {
  const remoteSession = { login_required: true, authenticated: false };
  const loginRequired = () => new DashboardApiError("Login required", 401, "login_required");

  it("loads the session state under the session key", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockResolvedValue(remoteSession);
    const { result } = renderHook(() => useSession({ load }), { wrapper: createQueryWrapper(queryClient) });
    await waitFor(() => expect(result.current.data).toEqual(remoteSession));
    expect(load).toHaveBeenCalledWith(expect.any(AbortSignal));
    expect(queryClient.getQueryData(["session"])).toEqual(remoteSession);
  });

  it("posts the token on login, then refetches every active query", async () => {
    const queryClient = createTestQueryClient();
    const wrapper = createQueryWrapper(queryClient);
    const loadSession = vi.fn().mockResolvedValue(remoteSession);
    const loadQuotas = vi.fn().mockResolvedValue(sampleQuotas);
    const doLogin = vi.fn().mockResolvedValue(undefined);
    const { result } = renderHook(() => ({ session: useSession({ load: loadSession }), quotas: useQuotas({ load: loadQuotas }), login: useLogin({ login: doLogin }) }), {
      wrapper,
    });
    await waitFor(() => expect(result.current.quotas.data).toBeDefined());
    await waitFor(() => expect(result.current.session.data).toBeDefined());

    await act(async () => {
      await result.current.login.mutateAsync("tok-1");
    });

    expect(doLogin).toHaveBeenCalledWith("tok-1");
    expect(loadSession).toHaveBeenCalledTimes(2);
    expect(loadQuotas).toHaveBeenCalledTimes(2);
  });

  it("keeps the error and refetches nothing when the login fails", async () => {
    const queryClient = createTestQueryClient();
    const loadSession = vi.fn().mockResolvedValue(remoteSession);
    const doLogin = vi.fn().mockRejectedValue(new DashboardApiError("Invalid token", 401, "invalid_token"));
    const { result } = renderHook(() => ({ session: useSession({ load: loadSession }), login: useLogin({ login: doLogin }) }), { wrapper: createQueryWrapper(queryClient) });
    await waitFor(() => expect(result.current.session.data).toBeDefined());

    await act(async () => {
      await result.current.login.mutateAsync("wrong").catch(() => {});
    });

    await waitFor(() => expect(result.current.login.error).toMatchObject({ code: "invalid_token" }));
    expect(loadSession).toHaveBeenCalledTimes(1);
  });

  it("leaves the token in neither the query cache nor the mutation cache once the login view unmounts", async () => {
    const queryClient = createTestQueryClient();
    const { result, unmount } = renderHook(() => useLogin({ login: vi.fn().mockResolvedValue(undefined) }), { wrapper: createQueryWrapper(queryClient) });
    await act(async () => {
      await result.current.mutateAsync("tok-secret");
    });
    unmount();
    expect(
      JSON.stringify(
        queryClient
          .getQueryCache()
          .getAll()
          .map((query) => query.state),
      ),
    ).not.toContain("tok-secret");
    await waitFor(() => expect(queryClient.getMutationCache().getAll()).toHaveLength(0));
  });

  it("posts logout, then refetches every active query", async () => {
    const queryClient = createTestQueryClient();
    const loadSession = vi.fn().mockResolvedValue({ login_required: true, authenticated: true });
    const doLogout = vi.fn().mockResolvedValue(undefined);
    const { result } = renderHook(() => ({ session: useSession({ load: loadSession }), logout: useLogout({ logout: doLogout }) }), { wrapper: createQueryWrapper(queryClient) });
    await waitFor(() => expect(result.current.session.data).toBeDefined());

    await act(async () => {
      await result.current.logout.mutateAsync();
    });

    expect(doLogout).toHaveBeenCalledTimes(1);
    expect(loadSession).toHaveBeenCalledTimes(2);
  });

  it("reports a login_required error from any query, and clears it once a refetch succeeds", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockRejectedValueOnce(loginRequired()).mockResolvedValue(sampleQuotas);
    const { result } = renderHook(() => ({ quotas: useQuotas({ load }), loginRequired: useLoginRequired() }), { wrapper: createQueryWrapper(queryClient) });
    await waitFor(() => expect(result.current.loginRequired).toBe(true));

    await act(async () => {
      await queryClient.invalidateQueries();
    });

    await waitFor(() => expect(result.current.loginRequired).toBe(false));
  });

  it("ignores a login_required error held by a query that is no longer enabled", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockRejectedValue(loginRequired());
    const { result, rerender } = renderHook(({ enabled }) => ({ overview: useOverview({ load, enabled }), loginRequired: useLoginRequired() }), {
      wrapper: createQueryWrapper(queryClient),
      initialProps: { enabled: true },
    });
    await waitFor(() => expect(result.current.loginRequired).toBe(true));

    rerender({ enabled: false });

    await waitFor(() => expect(result.current.loginRequired).toBe(false));
  });

  it("ignores errors other than login_required", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockRejectedValue(new DashboardApiError("Boom", 500, "http_error"));
    const { result } = renderHook(() => ({ quotas: useQuotas({ load }), loginRequired: useLoginRequired() }), { wrapper: createQueryWrapper(queryClient) });
    await waitFor(() => expect(result.current.quotas.error).not.toBeNull());
    expect(result.current.loginRequired).toBe(false);
  });
});
