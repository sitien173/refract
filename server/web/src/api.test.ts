import { describe, expect, it, vi } from "vitest";
import {
  CardDetailResponseSchema,
  CardStateSchema,
  CardsResponseSchema,
  DashboardApiError,
  getJob,
  getJobOutput,
  getJobs,
  getStats,
  getTargets,
  postJobAction,
  StatsResponseSchema,
  submitFromJob,
} from "./api";

function response(status: number, body: unknown, json = vi.fn().mockResolvedValue(body)) {
  return { ok: status >= 200 && status < 300, status, json } as unknown as Response;
}

const sampleJobSummary = {
  id: "job-1",
  state: "running",
  project_id: null,
  project_root: null,
  workflow: null,
  profile: null,
  target: null,
  session: null,
  from_job: "",
  failure_kind: null,
  created_at: "2026-11-07T00:00:00Z",
  updated_at: "2026-11-07T00:00:00Z",
};

const sampleJobDetail = {
  ...sampleJobSummary,
  started_at: null,
  finished_at: null,
  prompt: "test prompt",
  result: {
    text: null,
    error: null,
    failure_kind: null,
    model: null,
    duration_ms: null,
    tokens: {},
  },
  pending_question: null,
};

const sampleOutputPage = { events: [], next: 0, has_more: false, available: true, state: "running", terminal: false };

describe("dashboard API", () => {
  it("uses encoded identifiers and no-store cache", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { jobs: [sampleJobSummary], next_cursor: null, options: { states: [], projects: [], workflows: [], targets: [] } }));
    await getJobs({ state: "running" }, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenCalledWith(expect.stringContaining("state=running"), expect.objectContaining({ cache: "no-store" }));
    fetcher.mockClear();
    fetcher.mockResolvedValue(response(200, sampleJobDetail));
    await getJob("a/b?c", fetcher as typeof fetch);
    expect(fetcher.mock.calls[0][0]).toBe("/dashboard/api/jobs/a%2Fb%3Fc");
    expect(fetcher.mock.calls[0][1]).toMatchObject({ cache: "no-store" });
  });

  it("keeps timeout_s and target_count optional on job detail and parses them when present", async () => {
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, sampleJobDetail))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, timeout_s: 900, target_count: 2 }));
    const legacy = await getJob("j1", fetcher as typeof fetch);
    expect(legacy.timeout_s).toBeUndefined();
    expect(legacy.target_count).toBeUndefined();
    const current = await getJob("j1", fetcher as typeof fetch);
    expect(current).toMatchObject({ timeout_s: 900, target_count: 2 });
  });

  it("preserves event ts on output pages and parses events with a missing or invalid ts", async () => {
    const events = [
      { kind: "notice", ts: 1790000000000, data: {} },
      { kind: "notice", data: {} },
    ];
    const fetcher = vi.fn().mockResolvedValue(response(200, { ...sampleOutputPage, events }));
    const page = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(page.events[0].ts).toBe(1790000000000);
    expect(page.events[1].ts).toBeUndefined();
    fetcher.mockResolvedValue(
      response(200, {
        ...sampleOutputPage,
        events: [
          { kind: "notice", ts: "soon" },
          { kind: "notice", ts: null },
          { kind: "notice", ts: 7 },
        ],
      }),
    );
    const bad = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(bad.events.map((e) => e.ts)).toEqual([undefined, undefined, 7]);
    expect(bad.events[0].kind).toBe("notice");
  });

  it("posts answer JSON with question_id and answer and CSRF headers", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { job_id: "j1", state: "running", success: true }));
    await postJobAction("j1", "answer", { question_id: "q1", answer: "yes" }, fetcher as typeof fetch);
    expect(fetcher.mock.calls[0][1]).toMatchObject({
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ question_id: "q1", answer: "yes" }),
      cache: "no-store",
    });
  });

  it("posts a copy of a job to the jobs route with CSRF headers", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { job_id: "j2", state: "queued", from_job: "j1" }));
    await expect(submitFromJob("j1", {}, fetcher as typeof fetch)).resolves.toEqual({ job_id: "j2", state: "queued", from_job: "j1" });
    expect(fetcher.mock.calls[0][0]).toBe("/dashboard/api/jobs");
    expect(fetcher.mock.calls[0][1]).toMatchObject({
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ from_job: "j1" }),
    });
    await submitFromJob("j1", { target: "pi", fresh: true }, fetcher as typeof fetch);
    expect(fetcher.mock.calls[1][1]).toMatchObject({ body: JSON.stringify({ from_job: "j1", target: "pi", fresh: true }) });
  });

  it("surfaces the error code of a rejected copy", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(409, { error: "Job is not finished", code: "invalid_state" }));
    await expect(submitFromJob("j1", {}, fetcher as typeof fetch)).rejects.toMatchObject({ status: 409, code: "invalid_state" });
  });

  it("preserves status and error code for JSON errors including 409", async () => {
    for (const [status, code] of [
      [400, "bad_request"],
      [409, "invalid_state"],
    ] as const) {
      const fetcher = vi.fn().mockResolvedValue(response(status, { error: "Request failed", code }));
      try {
        await postJobAction("j1", "answer", {}, fetcher as typeof fetch);
        throw Error("expected rejection");
      } catch (error) {
        expect(error).toMatchObject({ status, code });
      }
    }
  });

  it("handles non-JSON error bodies without losing HTTP status", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(502, null, vi.fn().mockRejectedValue(Error("Unexpected token"))));
    try {
      await getJobs({}, fetcher as typeof fetch);
      throw Error("expected rejection");
    } catch (error) {
      expect(error).toMatchObject({ status: 502 });
      expect(error).toBeInstanceOf(Error);
    }
  });

  it("throws DashboardApiError with invalid_response when payload fails schema validation", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { invalid_field: "unexpected" }));
    try {
      await getJob("job-1", fetcher as typeof fetch);
      throw new Error("expected rejection");
    } catch (error) {
      expect(error).toBeInstanceOf(DashboardApiError);
      expect(error).toMatchObject({ status: 200, code: "invalid_response" });
    }
  });

  it("passes AbortSignal to fetch across all API calls", async () => {
    const controller = new AbortController();
    const signal = controller.signal;

    const fetcher = vi.fn().mockImplementation((url: string) => {
      if (url.includes("/output")) {
        return Promise.resolve(response(200, { events: [], next: 0, has_more: false, available: true, state: "running", terminal: false }));
      }
      if (url.includes("/targets")) {
        return Promise.resolve(
          response(200, {
            targets: [],
            config: {
              attempted_at: "",
              successful_at: "",
              source_path: "",
              modification_time: "",
              revision: "",
              valid: true,
              latest_error: "",
              last_known_good_revision: "",
            },
          }),
        );
      }
      if (url.includes("/jobs/") && url.includes("/cancel")) {
        return Promise.resolve(response(200, { job_id: "j1", state: "cancelled", success: true }));
      }
      if (url.includes("/jobs/")) {
        return Promise.resolve(response(200, sampleJobDetail));
      }
      return Promise.resolve(response(200, { jobs: [], next_cursor: null, options: { states: [], projects: [], workflows: [], targets: [] } }));
    });

    await getJobs({}, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getJob("j1", fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getJobOutput("j1", 0, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getTargets(fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await postJobAction("j1", "cancel", {}, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));
  });

  it("accepts lenient schemas: extra fields, unknown breaker_state, and record event payloads", async () => {
    const fetcher = vi.fn().mockImplementation((url: string) => {
      if (url.includes("/output")) {
        return Promise.resolve(
          response(200, {
            events: [{ kind: "custom", seq: 1, extra_nested: { foo: "bar" } }],
            next: 1,
            has_more: false,
            available: true,
            state: "running",
            terminal: false,
            extra_output_field: "ignored",
          }),
        );
      }
      if (url.includes("/targets")) {
        return Promise.resolve(
          response(200, {
            targets: [
              {
                id: "t1",
                model: "m1",
                backend: "b1",
                max_concurrency: 1,
                active: 0,
                healthy: true,
                circuit_open_until: "",
                breaker_state: "custom_unknown_breaker_state",
                cooldown_s: 0,
                probing: false,
                extra_target_info: 42,
              },
            ],
            config: {
              attempted_at: "",
              successful_at: "",
              source_path: "",
              modification_time: "",
              revision: "",
              valid: true,
              latest_error: "",
              last_known_good_revision: "",
            },
          }),
        );
      }
      return Promise.resolve(response(200, {}));
    });

    const output = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(output.events[0]).toMatchObject({ kind: "custom", seq: 1 });

    const targets = await getTargets(fetcher as typeof fetch);
    expect(targets.targets[0]?.breaker_state).toBe("custom_unknown_breaker_state");
  });

  it("validates card list and detail schemas", () => {
    const validCard = {
      id: "card-1",
      project_id: "p1",
      project_root: "/path/to/p1",
      title: "Card 1",
      state: "todo",
      job_ids: ["job-1"],
      created_at: "2026-11-08T00:00:00Z",
      updated_at: "2026-11-08T00:00:00Z",
    };
    const validList = {
      cards: [validCard, { ...validCard, id: "card-2", state: "in_review" }, { ...validCard, id: "card-3", state: "done" }, { ...validCard, id: "card-4", state: "cancelled" }],
      truncated: false,
      options: { projects: [{ id: "p1", root: "/path/to/p1" }] },
    };
    expect(CardsResponseSchema.safeParse(validList).success).toBe(true);

    const validDetail = {
      card: { ...validCard, body: "Detailed description" },
      moves: [
        { from_state: null, to_state: "todo", note: "Created", at: "2026-11-08T00:00:00Z" },
        { from_state: "todo", to_state: "in_progress", note: "Started", at: "2026-11-08T01:00:00Z" },
      ],
      jobs: [
        { id: "job-1", workflow: "build", state: "succeeded", target: "local", available: true },
        { id: "job-pruned", workflow: null, state: null, target: null, available: false },
      ],
    };
    expect(CardDetailResponseSchema.safeParse(validDetail).success).toBe(true);

    // Rejects a card without state
    const { state: _, ...withoutState } = validCard;
    expect(CardsResponseSchema.safeParse({ ...validList, cards: [withoutState] }).success).toBe(false);

    // Rejects a state outside the five values
    expect(CardStateSchema.safeParse("unknown_state").success).toBe(false);
    expect(CardsResponseSchema.safeParse({ ...validList, cards: [{ ...validCard, state: "unknown_state" }] }).success).toBe(false);
  });
});

// Copied from a real `get_stats(days=7, tz_offset_minutes=0)` result over four seeded jobs.
const sampleStats = {
  days: 7,
  work_delegated: {
    by_workflow: {
      consult: {
        succeeded: 1,
        failed: 1,
      },
      implement: {
        failed: 1,
        succeeded: 1,
      },
    },
    by_state: {
      succeeded: 2,
      failed: 2,
    },
    breakdown: [
      { profile: "default", workflow: "consult", target: "t1", state: "succeeded", jobs: 1 },
      { profile: "default", workflow: "consult", target: "t1", state: "failed", jobs: 1 },
      { profile: "default", workflow: "implement", target: "t2", state: "failed", jobs: 1 },
      { profile: "default", workflow: "implement", target: "t2", state: "succeeded", jobs: 1 },
    ],
    worker_hours: 0.075,
    success_rate: 0.5,
    daily: {
      "2026-11-09": {
        succeeded: 1,
        failed: 1,
      },
      "2026-11-10": {
        succeeded: 1,
        failed: 1,
      },
    },
  },
  failover_saves: {
    skipped_targets: 1,
    retries: 1,
    attempts_by_reason: { initial: 4, retry: 1, fresh_session: 1, fallback: 1 },
    unknown_skipped_targets: 1,
    unknown_attempts: 1,
  },
  tokens: {
    by_backend: {
      codex: {
        input: 1000,
        uncached_input: 600,
        output: 200,
        cache_read: 400,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.4,
      },
      claude: {
        input: 1300,
        uncached_input: 1030,
        output: 400,
        cache_read: 150,
        cache_write: 120,
        jobs: 2,
        cache_hit_ratio: 0.1271186440677966,
      },
      unassigned: {
        input: 0,
        uncached_input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.0,
      },
    },
    by_model: {
      "gpt-x": {
        input: 1000,
        uncached_input: 600,
        output: 200,
        cache_read: 400,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.4,
      },
      "claude-y": {
        input: 1300,
        uncached_input: 1030,
        output: 400,
        cache_read: 150,
        cache_write: 120,
        jobs: 2,
        cache_hit_ratio: 0.1271186440677966,
      },
      unassigned: {
        input: 0,
        uncached_input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.0,
      },
    },
    by_target: {
      t1: {
        input: 1000,
        uncached_input: 600,
        output: 200,
        cache_read: 400,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.4,
      },
      t2: {
        input: 1300,
        uncached_input: 1030,
        output: 400,
        cache_read: 150,
        cache_write: 120,
        jobs: 2,
        cache_hit_ratio: 0.1271186440677966,
      },
      unassigned: {
        input: 0,
        uncached_input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.0,
      },
    },
  },
};

describe("stats API", () => {
  it("requests the window and UTC offset and parses a real response", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, sampleStats));
    const stats = await getStats(7, -300, fetcher);
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/stats?days=7&tz_offset_minutes=-300", expect.objectContaining({ cache: "no-store" }));
    expect(stats).toEqual(sampleStats);
    expect(stats.tokens.by_model.unassigned.cache_hit_ratio).toBe(0);
  });

  it("validates work_delegated breakdown rows", () => {
    const withBreakdown = {
      ...sampleStats,
      work_delegated: {
        ...sampleStats.work_delegated,
        breakdown: [
          { profile: "default", workflow: "consult", target: "t1", state: "succeeded", jobs: 1 },
          { profile: "default", workflow: "consult", target: "t1", state: "failed", jobs: 1 },
        ],
      },
    };
    const parsed = StatsResponseSchema.parse(withBreakdown);
    expect(parsed.work_delegated.breakdown).toEqual([
      { profile: "default", workflow: "consult", target: "t1", state: "succeeded", jobs: 1 },
      { profile: "default", workflow: "consult", target: "t1", state: "failed", jobs: 1 },
    ]);
  });

  it("accepts empty maps and rejects a missing or mistyped field", () => {
    const empty = {
      days: 1,
      work_delegated: { by_workflow: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
      failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
      tokens: { by_backend: {}, by_model: {}, by_target: {} },
    };
    expect(StatsResponseSchema.safeParse(empty).success).toBe(true);
    const { days: _, ...withoutDays } = empty;
    expect(StatsResponseSchema.safeParse(withoutDays).success).toBe(false);
    expect(StatsResponseSchema.safeParse({ ...empty, work_delegated: { ...empty.work_delegated, worker_hours: "0" } }).success).toBe(false);
  });

  it("maps an error response to DashboardApiError", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(400, { error: "days must be one of 1, 7, 30, or 365", code: "invalid_request" }));
    await expect(getStats(7, 0, fetcher)).rejects.toMatchObject({ status: 400, code: "invalid_request" });
  });
});
