import { describe, expect, it, vi } from "vitest";
import {
  DashboardApiError,
  getJob,
  getJobOutput,
  getJobs,
  getQuotas,
  getStats,
  ProviderQuotaSchema,
  postJobAction,
  QuotasSchema,
  QuotaWindowSchema,
  StatsSchema,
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
  agent: null,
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

const sampleQuotas = {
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
          used_percent: 22.5,
          window_minutes: 300,
          resets_at: "2026-12-08T12:10:00+00:00",
        },
        {
          id: "custom_bucket",
          label: "custom_bucket",
          used_percent: 40,
          window_minutes: null,
          resets_at: null,
        },
      ],
    },
    {
      id: "codex",
      label: "Codex",
      status: "no_login",
      stale: false,
      fetched_at: null,
      hint: "Run `codex` once",
      windows: [],
    },
    {
      id: "antigravity",
      label: "Antigravity",
      status: "unavailable",
      stale: true,
      fetched_at: "2026-12-08T09:50:00+00:00",
      hint: "Start Antigravity",
      windows: [
        {
          id: "flash",
          label: "Flash",
          used_percent: 100,
          window_minutes: 1440,
          resets_at: null,
        },
      ],
    },
  ],
};

const sampleStats = {
  days: 7,
  work_delegated: {
    by_agent: { implement: { succeeded: 2, failed: 1 }, review: { succeeded: 1 } },
    by_state: { succeeded: 3, failed: 1 },
    breakdown: [
      { profile: "default", agent: "implement", target: "cc/opus", state: "succeeded", jobs: 2 },
      { profile: "default", agent: "implement", target: "cc/opus", state: "failed", jobs: 1 },
      { profile: "default", agent: "review", target: "codex/gpt-5", state: "succeeded", jobs: 1 },
    ],
    worker_hours: 1.5,
    success_rate: 0.75,
    daily: {
      "2026-12-07": { succeeded: 1, failed: 1 },
      "2026-12-08": { succeeded: 2, failed: 0 },
    },
  },
  failover_saves: {
    skipped_targets: 1,
    retries: 2,
    attempts_by_reason: { initial: 4, fallback: 1, retry: 1 },
    unknown_skipped_targets: 0,
    unknown_attempts: 0,
  },
  tokens: {
    by_backend: {
      claude: {
        input: 2500,
        uncached_input: 1500,
        output: 600,
        cache_read: 800,
        cache_write: 200,
        jobs: 3,
        cache_hit_ratio: 800 / 2300,
      },
      codex: {
        input: 1000,
        uncached_input: 600,
        output: 300,
        cache_read: 400,
        cache_write: 0,
        jobs: 1,
        cache_hit_ratio: 0.4,
      },
    },
    by_model: {
      "claude-opus": {
        input: 2500,
        uncached_input: 1500,
        output: 600,
        cache_read: 800,
        cache_write: 200,
        jobs: 3,
        cache_hit_ratio: 800 / 2300,
      },
    },
    by_target: {
      "cc/opus": {
        input: 2500,
        uncached_input: 1500,
        output: 600,
        cache_read: 800,
        cache_write: 200,
        jobs: 3,
        cache_hit_ratio: 800 / 2300,
      },
    },
  },
};

describe("dashboard API", () => {
  it("uses encoded identifiers and no-store cache", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { jobs: [sampleJobSummary], next_cursor: null, options: { states: [], projects: [], agents: [], targets: [] } }));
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

  it("parses job detail steps for null, omitted, and all valid statuses", async () => {
    const steps = [
      { title: "Plan", status: "done" },
      { title: "Build", status: "in_progress" },
      { title: "Skip", status: "skipped" },
      { title: "Check", status: "failed" },
      { title: "Ship", status: "pending" },
    ];
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, sampleJobDetail))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, steps: null }))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, steps }));

    const omitted = await getJob("j1", fetcher as typeof fetch);
    expect(omitted.steps).toBeUndefined();

    const empty = await getJob("j1", fetcher as typeof fetch);
    expect(empty.steps).toBeNull();

    const populated = await getJob("j1", fetcher as typeof fetch);
    expect(populated.steps).toEqual(steps);
  });

  it("rejects job detail payloads with invalid steps", async () => {
    for (const badSteps of [[{ title: "Run", status: "running" }], [{ title: 42, status: "done" }], "not-an-array"]) {
      const fetcher = vi.fn().mockResolvedValue(response(200, { ...sampleJobDetail, steps: badSteps }));
      await expect(getJob("j1", fetcher as typeof fetch)).rejects.toMatchObject({
        name: "DashboardApiError",
        status: 200,
        code: "invalid_response",
      });
    }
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
      if (url.includes("/jobs/") && url.includes("/cancel")) {
        return Promise.resolve(response(200, { job_id: "j1", state: "cancelled", success: true }));
      }
      if (url.includes("/jobs/")) {
        return Promise.resolve(response(200, sampleJobDetail));
      }
      return Promise.resolve(response(200, { jobs: [], next_cursor: null, options: { states: [], projects: [], agents: [], targets: [] } }));
    });

    await getJobs({}, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getJob("j1", fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getJobOutput("j1", 0, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await postJobAction("j1", "cancel", {}, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));
  });

  it("accepts lenient schemas: extra fields and record event payloads", async () => {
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
      return Promise.resolve(response(200, {}));
    });

    const output = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(output.events[0]).toMatchObject({ kind: "custom", seq: 1 });
  });

  it("parses valid quotas payloads including nullable fields and every known status", async () => {
    const windowParsed = QuotaWindowSchema.safeParse({
      id: "custom",
      label: "Custom",
      used_percent: 0,
      window_minutes: null,
      resets_at: null,
    });
    expect(windowParsed.success).toBe(true);

    for (const status of ["ok", "disabled", "no_login", "login_expired", "unavailable", "error"] as const) {
      const providerParsed = ProviderQuotaSchema.safeParse({
        id: "claude",
        label: "Claude",
        status,
        stale: false,
        fetched_at: null,
        hint: null,
        windows: [],
      });
      expect(providerParsed.success).toBe(true);
      if (providerParsed.success) {
        expect(providerParsed.data.status).toBe(status);
      }
    }

    const quotasParsed = QuotasSchema.safeParse(sampleQuotas);
    expect(quotasParsed.success).toBe(true);

    const controller = new AbortController();
    const fetcher = vi.fn().mockResolvedValue(response(200, sampleQuotas));
    const result = await getQuotas(fetcher as typeof fetch, controller.signal);

    expect(result).toEqual(sampleQuotas);
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/quotas", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
  });

  it("falls back unknown provider status values to error", async () => {
    const providerParsed = ProviderQuotaSchema.safeParse({
      id: "claude",
      label: "Claude",
      status: "rate_limited",
      stale: false,
      fetched_at: null,
      hint: "HTTP 429",
      windows: [],
    });
    expect(providerParsed.success).toBe(true);
    if (providerParsed.success) {
      expect(providerParsed.data.status).toBe("error");
    }

    const payload = {
      probing: true,
      providers: [
        {
          id: "codex",
          label: "Codex",
          status: "future_unknown_status",
          stale: false,
          fetched_at: null,
          hint: null,
          windows: [],
        },
      ],
    };
    const fetcher = vi.fn().mockResolvedValue(response(200, payload));
    const result = await getQuotas(fetcher as typeof fetch);
    expect(result.providers[0].status).toBe("error");
  });

  it("rejects malformed quotas payloads with invalid_response", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { probing: "yes", providers: [] }));
    await expect(getQuotas(fetcher as typeof fetch)).rejects.toMatchObject({
      name: "DashboardApiError",
      status: 200,
      code: "invalid_response",
    });
  });

  it("parses get_stats payloads and encodes days and tz_offset_minutes", async () => {
    const parsed = StatsSchema.safeParse(sampleStats);
    expect(parsed.success).toBe(true);

    const emptyStats = {
      days: 1,
      work_delegated: {
        by_agent: {},
        by_state: {},
        breakdown: [],
        worker_hours: 0,
        success_rate: 0,
        daily: {},
      },
      failover_saves: {
        skipped_targets: 0,
        retries: 0,
        attempts_by_reason: {},
        unknown_skipped_targets: 0,
        unknown_attempts: 0,
      },
      tokens: {
        by_backend: {},
        by_model: {},
        by_target: {},
      },
    };
    expect(StatsSchema.safeParse(emptyStats).success).toBe(true);

    const controller = new AbortController();
    const fetcher = vi.fn().mockResolvedValue(response(200, sampleStats));
    const result = await getStats(30, -420, fetcher as typeof fetch, controller.signal);

    expect(result).toEqual(sampleStats);
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/stats?days=30&tz_offset_minutes=-420", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
  });

  it("surfaces HTTP 400 and invalid_response errors on getStats", async () => {
    const badDaysFetcher = vi.fn().mockResolvedValue(response(400, { error: "days must be one of 1, 7, 30, or 365", code: "invalid_request" }));
    await expect(getStats(99, 0, badDaysFetcher as typeof fetch)).rejects.toMatchObject({
      name: "DashboardApiError",
      status: 400,
      code: "invalid_request",
    });

    const malformedFetcher = vi.fn().mockResolvedValue(response(200, { days: 7, tokens: {} }));
    await expect(getStats(7, 0, malformedFetcher as typeof fetch)).rejects.toMatchObject({
      name: "DashboardApiError",
      status: 200,
      code: "invalid_response",
    });
  });
});
