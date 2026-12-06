import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DashboardApiError, type JobDetail, type JobPage, type JobSummary } from "../api";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { LIVE_JOBS_QUERY_KEY, useBoardCards, useCardDetail, useJobDetail, useLiveJobs } from "./queries";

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

describe("queries hook", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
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

  it("polls board cards at 30 s intervals and switches to 5 s after an error", async () => {
    const queryClient = createTestQueryClient();
    let fail = false;
    const cardsData = { cards: [], truncated: false, options: { projects: [] } };
    const load = vi.fn().mockImplementation(() => {
      if (fail) return Promise.reject(new DashboardApiError("Network failure", 500, "network_error"));
      return Promise.resolve(cardsData);
    });

    renderHook(() => useBoardCards("p1", { load, enabled: true }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(load).toHaveBeenCalledTimes(2);

    // Error on next poll
    fail = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(load).toHaveBeenCalledTimes(3);

    // 1 s after error, should not poll because interval is 5 s
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(load).toHaveBeenCalledTimes(3);

    // 5 s total after error, should refetch
    fail = false;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000);
    });
    expect(load).toHaveBeenCalledTimes(4);
  });

  it("makes no request for useCardDetail with null id", async () => {
    const queryClient = createTestQueryClient();
    const load = vi.fn().mockResolvedValue({ card: {}, moves: [], jobs: [] });

    renderHook(() => useCardDetail(null, { load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).not.toHaveBeenCalled();
  });

  it("clears card selection on 404 for useCardDetail", async () => {
    const queryClient = createTestQueryClient();
    const onNotFound = vi.fn();
    const load = vi.fn().mockRejectedValue(new DashboardApiError("Card not found", 404, "unknown_card"));

    renderHook(() => useCardDetail("missing-card", { load, onNotFound }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(onNotFound).toHaveBeenCalledTimes(1);
  });

  it("loads live jobs with active=1&limit=200 under ['jobs', 'live'], filters to queued/running, sorts by priority and recency, and refetches on ['jobs'] invalidation", async () => {
    const queryClient = createTestQueryClient();
    const makeSummary = (overrides: Partial<JobSummary> & { id: string }): JobSummary => ({
      state: "running",
      project_id: "p1",
      project_root: "/repo/a",
      agent: "adviser",
      profile: "default",
      target: "t1",
      session: overrides.id,
      from_job: "",
      failure_kind: null,
      created_at: "2026-12-06T10:00:00Z",
      updated_at: "2026-12-06T10:00:00Z",
      ...overrides,
    });
    const page: JobPage = {
      jobs: [
        makeSummary({ id: "done-old-daemon", state: "succeeded", created_at: "2026-12-06T12:00:00Z", has_pending_question: true }),
        makeSummary({ id: "failed-old-daemon", state: "failed", created_at: "2026-12-06T11:59:00Z" }),
        makeSummary({ id: "cancelled-old-daemon", state: "cancelled", created_at: "2026-12-06T11:58:00Z" }),
        makeSummary({ id: "interrupted-old-daemon", state: "interrupted", created_at: "2026-12-06T11:57:00Z" }),
        makeSummary({ id: "queued-old", state: "queued", created_at: "2026-12-06T10:01:00Z" }),
        makeSummary({ id: "queued-new", state: "queued", created_at: "2026-12-06T10:05:00Z" }),
        makeSummary({ id: "run-old", state: "running", created_at: "2026-12-06T10:02:00Z" }),
        makeSummary({ id: "run-new", state: "running", created_at: "2026-12-06T10:06:00Z", has_pending_question: false }),
        makeSummary({ id: "ask-old", state: "running", created_at: "2026-12-06T10:03:00Z", has_pending_question: true }),
        makeSummary({ id: "ask-new", state: "running", created_at: "2026-12-06T10:07:00Z", has_pending_question: true }),
      ],
      next_cursor: null,
      options: { states: [], projects: [], agents: [], targets: [] },
    };
    const load = vi.fn().mockResolvedValue(page);

    expect(LIVE_JOBS_QUERY_KEY).toEqual(["jobs", "live"]);

    const { result } = renderHook(() => useLiveJobs({ load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith({ active: "1", limit: "200" }, expect.any(AbortSignal));
    expect(result.current.data?.map((job) => job.id)).toEqual(["ask-new", "ask-old", "run-new", "run-old", "queued-new", "queued-old"]);

    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: ["jobs"] });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(load).toHaveBeenCalledTimes(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(load).toHaveBeenCalledTimes(3);
  });
});
