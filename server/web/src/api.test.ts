import { describe, expect, it, vi } from "vitest";
import {
  AttemptSchema,
  answerSessionAsk,
  CoordinatorProgressSchema,
  closeProgress,
  DashboardApiError,
  dismissJob,
  getBoard,
  getBoardDiff,
  getBoards,
  getJob,
  getJobOutput,
  getJobs,
  getLive,
  getOverview,
  getPhaseJournal,
  getQuotas,
  getSession,
  getSessionAsks,
  getUpdate,
  JobDetailSchema,
  JobSummarySchema,
  LiveSchema,
  login,
  logout,
  OverviewActiveJobSchema,
  OverviewSchema,
  PhaseJournalSchema,
  ProviderQuotaSchema,
  postJobAction,
  QuotasSchema,
  QuotaWindowSchema,
  SessionAsksSchema,
  SessionSchema,
  submitFromJob,
  UpdateStatusSchema,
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

  it("parses optional repo metadata on job summaries and options.repos while keeping legacy payloads valid", async () => {
    const repoOptions = [
      {
        root: "/work/refract",
        worktrees: [
          { project_id: "p1", root: "/work/refract", branch: "main", removed: false },
          { project_id: "p2", root: "/work/refract/.claude/worktrees/feat", branch: "feat/ui", removed: false },
        ],
      },
    ];
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(
        response(200, {
          jobs: [sampleJobSummary],
          next_cursor: null,
          options: { states: [], projects: [{ id: "p1", root: "/work/refract" }], agents: [], targets: [] },
        }),
      )
      .mockResolvedValueOnce(
        response(200, {
          jobs: [{ ...sampleJobSummary, repo_root: null, branch: null, removed: null }],
          next_cursor: null,
          options: { states: [], projects: [], repos: null, agents: [], targets: [] },
        }),
      )
      .mockResolvedValueOnce(
        response(200, {
          jobs: [{ ...sampleJobSummary, project_id: "p2", project_root: "/work/refract/.claude/worktrees/feat", repo_root: "/work/refract", branch: "feat/ui", removed: false }],
          next_cursor: null,
          options: { states: [], projects: [{ id: "p1", root: "/work/refract" }], repos: repoOptions, agents: [], targets: [] },
        }),
      )
      .mockResolvedValueOnce(
        response(200, {
          jobs: [],
          next_cursor: null,
          options: {
            states: [],
            projects: [],
            repos: [{ root: "/work/refract", worktrees: [{ project_id: "p1", root: "/work/refract", branch: "main", removed: "no" }] }],
            agents: [],
            targets: [],
          },
        }),
      );

    const legacy = await getJobs({}, fetcher as typeof fetch);
    expect(legacy.jobs[0].repo_root).toBeUndefined();
    expect(legacy.options.repos).toBeUndefined();

    const unmapped = await getJobs({}, fetcher as typeof fetch);
    expect(unmapped.jobs[0]).toMatchObject({ repo_root: null, branch: null, removed: null });
    expect(unmapped.options.repos).toBeNull();

    const mapped = await getJobs({ repo: "/work/refract" }, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenLastCalledWith("/dashboard/api/jobs?repo=%2Fwork%2Frefract", expect.objectContaining({ cache: "no-store" }));
    expect(mapped.jobs[0]).toMatchObject({ repo_root: "/work/refract", branch: "feat/ui", removed: false });
    expect(mapped.options.repos).toEqual(repoOptions);

    await expect(getJobs({}, fetcher as typeof fetch)).rejects.toMatchObject({
      name: "DashboardApiError",
      status: 200,
      code: "invalid_response",
    });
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

  it("parses job detail attempts for omitted, null, empty, populated, and nullable fields", async () => {
    const attempts = [
      {
        seq: 1,
        reason: "initial",
        target: "primary",
        backend: "claude",
        model: "claude-sonnet",
        state: "failed",
        failure_kind: "rate_limit",
        started_at: "2026-11-08T10:00:00Z",
        finished_at: "2026-11-08T10:00:12Z",
        duration_ms: 12345,
        replay_safe: true,
        tokens: {
          context_used: 4000,
          context_window: 200000,
          input: 1200,
          output: 300,
          cache_read: 500,
          cache_write: 100,
        },
      },
      {
        seq: 2,
        reason: "fallback",
        target: "secondary",
        backend: "codex",
        model: null,
        state: "running",
        failure_kind: null,
        started_at: "2026-11-08T10:00:13Z",
        finished_at: null,
        duration_ms: null,
        replay_safe: false,
        tokens: {
          context_used: null,
          context_window: null,
          input: null,
          output: null,
          cache_read: null,
          cache_write: null,
        },
      },
    ];
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, sampleJobDetail))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, attempts: null }))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, attempts: [] }))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, attempts }));

    const omitted = await getJob("j1", fetcher as typeof fetch);
    expect(omitted.attempts).toBeUndefined();

    const emptyNull = await getJob("j1", fetcher as typeof fetch);
    expect(emptyNull.attempts).toBeNull();

    const emptyArr = await getJob("j1", fetcher as typeof fetch);
    expect(emptyArr.attempts).toEqual([]);

    const populated = await getJob("j1", fetcher as typeof fetch);
    expect(populated.attempts).toEqual(attempts);
    expect(AttemptSchema.safeParse({ ...attempts[1], tokens: null }).success).toBe(true);
  });

  it("rejects job detail payloads with invalid attempts", async () => {
    const validAttempt = {
      seq: 1,
      reason: "initial",
      target: "t1",
      backend: "claude",
      model: null,
      state: "succeeded",
      failure_kind: null,
      started_at: "2026-11-08T10:00:00Z",
      finished_at: "2026-11-08T10:00:01Z",
      duration_ms: 1000,
      replay_safe: false,
      tokens: { context_used: null, context_window: null, input: 10, output: 5, cache_read: 0, cache_write: 0 },
    };
    for (const badAttempts of ["not-an-array", [{ ...validAttempt, seq: "1" }], [{ ...validAttempt, replay_safe: "yes" }], [{ ...validAttempt, tokens: { input: "10" } }]]) {
      const fetcher = vi.fn().mockResolvedValue(response(200, { ...sampleJobDetail, attempts: badAttempts }));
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
});

const sampleOverview = {
  now: "2026-12-08T10:00:00+00:00",
  counts: { running: 1, queued: 1 },
  active: [
    {
      id: "job-running",
      state: "running",
      agent: "worker-implement",
      profile: "base",
      target: "codex-main",
      project_root: "/repo/app",
      created_at: "2026-12-08T09:50:00+00:00",
      started_at: "2026-12-08T09:51:00+00:00",
      attempt_seq: 1,
      attempt_started_at: "2026-12-08T09:51:00+00:00",
      timeout_s: 600,
      deadline_at: "2026-12-08T10:01:00+00:00",
      steps: { done: 2, total: 5, current: "Run tests" },
      pending_question: { question_id: "q-1", text: "Proceed with rollout?" },
    },
    {
      id: "job-queued",
      state: "queued",
      agent: "code-review",
      profile: "base",
      target: "",
      project_root: "",
      created_at: "2026-12-08T09:59:00+00:00",
      started_at: null,
      attempt_seq: null,
      attempt_started_at: null,
      timeout_s: 0,
      deadline_at: null,
      steps: null,
      pending_question: null,
    },
  ],
  recent_failures: {
    since: "2026-12-07T10:00:00+00:00",
    count: 2,
    jobs: [
      {
        id: "job-failed-1",
        agent: "worker-implement",
        target: "claude-main",
        failure_kind: "timeout",
        finished_at: "2026-12-08T09:30:00+00:00",
      },
      {
        id: "job-failed-2",
        agent: "adviser",
        target: "",
        failure_kind: null,
        finished_at: "2026-12-08T09:00:00+00:00",
      },
    ],
  },
};

describe("overview API", () => {
  it("loads /dashboard/api/overview with no-store cache, AbortSignal, and parses active jobs and recent failures", async () => {
    const controller = new AbortController();
    const fetcher = vi.fn().mockResolvedValue(response(200, { ...sampleOverview, extra_field: true }));

    const result = await getOverview(fetcher as typeof fetch, controller.signal);

    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/overview", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
    expect(result).toEqual(sampleOverview);
  });

  it("accepts nullable steps.current and rejects malformed overview payloads", async () => {
    const withNullCurrent = {
      ...sampleOverview,
      active: [{ ...sampleOverview.active[0], steps: { done: 2, total: 2, current: null } }],
    };
    expect(OverviewSchema.safeParse(withNullCurrent).success).toBe(true);
    expect(OverviewSchema.safeParse({ ...sampleOverview, counts: { running: "1", queued: 0 } }).success).toBe(false);

    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(503, { error: "Daemon starting", code: "unavailable" }))
      .mockResolvedValueOnce(response(200, { now: "2026-12-08T10:00:00Z" }));

    await expect(getOverview(fetcher as typeof fetch)).rejects.toMatchObject({ name: "DashboardApiError", status: 503, code: "unavailable" });
    await expect(getOverview(fetcher as typeof fetch)).rejects.toMatchObject({ name: "DashboardApiError", status: 200, code: "invalid_response" });
  });

  it("parses coordinator_progress snapshots and effective_reasoning while keeping them optional", () => {
    const progress = [
      {
        repo_root: "/work/refract",
        title: "Phase 4",
        steps: [
          { title: "Schemas", status: "done" },
          { title: "Cards", status: "in_progress" },
        ],
        first_seen_at: "2026-12-10T09:00:00+00:00",
        updated_at: "2026-12-10T09:05:00+00:00",
        finished_at: null,
      },
      {
        repo_root: "/work/other",
        title: "Phase 1",
        steps: [{ title: "Done", status: "done" }],
        first_seen_at: "2026-12-10T08:00:00+00:00",
        updated_at: "2026-12-10T08:10:00+00:00",
        finished_at: "2026-12-10T08:10:00+00:00",
      },
    ];
    expect(CoordinatorProgressSchema.safeParse(progress[0]).success).toBe(true);
    expect(CoordinatorProgressSchema.safeParse({ ...progress[0], steps: [{ title: "Bad", status: "unknown" }] }).success).toBe(false);

    const parsedOverview = OverviewSchema.parse({
      ...sampleOverview,
      coordinator_progress: progress,
      active: [
        { ...sampleOverview.active[0], effective_reasoning: "high" },
        { ...sampleOverview.active[1], effective_reasoning: "" },
      ],
    });
    expect(parsedOverview.coordinator_progress).toEqual(progress);
    expect(parsedOverview.active[0].effective_reasoning).toBe("high");
    expect(parsedOverview.active[1].effective_reasoning).toBe("");
    expect(OverviewSchema.safeParse({ ...sampleOverview, coordinator_progress: null }).success).toBe(true);
    expect(OverviewActiveJobSchema.parse({ ...sampleOverview.active[0], effective_reasoning: null }).effective_reasoning).toBeNull();
  });

  it("parses coordinator_progress branch as a string, as null, and when absent", () => {
    const base = {
      repo_root: "/work/refract",
      title: "Phase 2",
      steps: [{ title: "Card", status: "in_progress" }],
      first_seen_at: "2026-12-10T09:00:00+00:00",
      updated_at: "2026-12-10T09:05:00+00:00",
      finished_at: null,
    };
    expect(CoordinatorProgressSchema.parse({ ...base, branch: "feat/x" }).branch).toBe("feat/x");
    expect(CoordinatorProgressSchema.parse({ ...base, branch: null }).branch).toBeNull();
    const absent = CoordinatorProgressSchema.safeParse(base);
    expect(absent.success).toBe(true);
    expect(absent.data?.branch).toBeUndefined();
  });

  it("parses repository fields on active jobs and main_repo_root on coordinator_progress", () => {
    const job = sampleOverview.active[0];
    expect(OverviewActiveJobSchema.parse({ ...job, repo_root: "/work/refract", branch: "refract/plan/phase-04" })).toMatchObject({
      repo_root: "/work/refract",
      branch: "refract/plan/phase-04",
    });
    expect(OverviewActiveJobSchema.parse({ ...job, repo_root: null, branch: null })).toMatchObject({ repo_root: null, branch: null });
    const absentJob = OverviewActiveJobSchema.parse(job);
    expect(absentJob.repo_root).toBeUndefined();
    expect(absentJob.branch).toBeUndefined();

    const progress = {
      repo_root: "/work/refract/.worktrees/a",
      title: "Phase 2",
      steps: [{ title: "Card", status: "in_progress" }],
      first_seen_at: "2026-12-10T09:00:00+00:00",
      updated_at: "2026-12-10T09:05:00+00:00",
      finished_at: null,
    };
    expect(CoordinatorProgressSchema.parse({ ...progress, main_repo_root: "/work/refract" }).main_repo_root).toBe("/work/refract");
    expect(CoordinatorProgressSchema.parse({ ...progress, main_repo_root: null }).main_repo_root).toBeNull();
    expect(CoordinatorProgressSchema.parse(progress).main_repo_root).toBeUndefined();
  });

  it("parses effective_reasoning on job summary and detail, and reasoning on attempts", () => {
    expect(JobSummarySchema.parse({ ...sampleJobSummary, effective_reasoning: "medium" }).effective_reasoning).toBe("medium");
    expect(JobSummarySchema.parse({ ...sampleJobSummary, effective_reasoning: "" }).effective_reasoning).toBe("");
    expect(JobSummarySchema.parse({ ...sampleJobSummary, effective_reasoning: null }).effective_reasoning).toBeNull();
    expect(JobSummarySchema.parse(sampleJobSummary).effective_reasoning).toBeUndefined();

    expect(JobDetailSchema.parse({ ...sampleJobDetail, effective_reasoning: "high" }).effective_reasoning).toBe("high");
    expect(JobDetailSchema.parse(sampleJobDetail).effective_reasoning).toBeUndefined();

    const baseAttempt = {
      seq: 1,
      reason: "initial",
      target: "primary",
      backend: "claude",
      model: "claude-sonnet",
      state: "succeeded",
      failure_kind: null,
      started_at: "2026-11-08T10:00:00Z",
      finished_at: "2026-11-08T10:00:12Z",
      duration_ms: 12345,
      replay_safe: true,
      tokens: null,
    };
    expect(AttemptSchema.parse({ ...baseAttempt, reasoning: "high" }).reasoning).toBe("high");
    expect(AttemptSchema.parse({ ...baseAttempt, reasoning: "" }).reasoning).toBe("");
    expect(AttemptSchema.parse({ ...baseAttempt, reasoning: null }).reasoning).toBeNull();
    expect(AttemptSchema.parse(baseAttempt).reasoning).toBeUndefined();
  });
});

describe("update API", () => {
  it("loads /dashboard/api/update with no-store cache and AbortSignal for update and no-update responses", async () => {
    const controller = new AbortController();
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, { update_available: true, latest_version: "4.2.0", extra: "ignored" }))
      .mockResolvedValueOnce(response(200, { update_available: false, latest_version: null }));

    const available = await getUpdate(fetcher as typeof fetch, controller.signal);
    expect(fetcher).toHaveBeenNthCalledWith(1, "/dashboard/api/update", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
    expect(available).toEqual({ update_available: true, latest_version: "4.2.0" });

    const none = await getUpdate(fetcher as typeof fetch, controller.signal);
    expect(fetcher).toHaveBeenNthCalledWith(2, "/dashboard/api/update", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
    expect(none).toEqual({ update_available: false, latest_version: null });
  });

  it("validates version strings strictly as 1-9 digit X.Y.Z tuples or null", () => {
    for (const valid of [
      { update_available: false, latest_version: null },
      { update_available: true, latest_version: "0.0.0" },
      { update_available: true, latest_version: "4.2.0" },
      { update_available: true, latest_version: "999999999.10.2" },
    ]) {
      expect(UpdateStatusSchema.safeParse(valid).success).toBe(true);
    }

    for (const badVersion of ["v4.2.0", "4.2", "4.2.0.1", "4.2.0-rc1", "4.2.0\n", "1234567890.0.0", "", " 4.2.0 ", "<script>alert(1)</script>"]) {
      expect(UpdateStatusSchema.safeParse({ update_available: true, latest_version: badVersion }).success).toBe(false);
    }

    expect(UpdateStatusSchema.safeParse({ update_available: "true", latest_version: "4.2.0" }).success).toBe(false);
    expect(UpdateStatusSchema.safeParse({ update_available: true, latest_version: 42 }).success).toBe(false);
    expect(UpdateStatusSchema.safeParse({ update_available: true }).success).toBe(false);
  });

  it("rejects invalid version strings and HTTP errors with DashboardApiError", async () => {
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, { update_available: true, latest_version: "v4.2.0" }))
      .mockResolvedValueOnce(response(503, { error: "Daemon starting", code: "unavailable" }));

    await expect(getUpdate(fetcher as typeof fetch)).rejects.toMatchObject({
      name: "DashboardApiError",
      status: 200,
      code: "invalid_response",
    });
    await expect(getUpdate(fetcher as typeof fetch)).rejects.toMatchObject({
      name: "DashboardApiError",
      status: 503,
      code: "unavailable",
    });
  });
});

const sampleLive = {
  generated_at: "2026-12-08T10:00:05+00:00",
  counts: { running: 2, queued: 1 },
  jobs: [
    {
      id: "job-live-1",
      state: "running",
      agent: "worker-implement",
      profile: "base",
      target: "codex-main",
      model: "gpt-5",
      project_root: "/repo/app",
      started_at: "2026-12-08T09:51:00+00:00",
      updated_at: "2026-12-08T10:00:04+00:00",
      steps: [
        { title: "Read files", status: "done" },
        { title: "Write tests", status: "in_progress" },
      ],
      events_committed: 12,
      pending_question: true,
      latest: [
        { seq: 10, ts: 1796724001000, kind: "assistant", text: "Running vitest" },
        { seq: 11, ts: "2026-12-08T10:00:02Z", kind: "tool_use", text: "edit api.ts" },
        { seq: 12, ts: null, kind: "notice", text: "Waiting for answer" },
      ],
    },
    {
      id: "job-live-2",
      state: "running",
      agent: null,
      profile: null,
      target: null,
      model: null,
      project_root: null,
      started_at: null,
      updated_at: "2026-12-08T10:00:00+00:00",
      steps: null,
      events_committed: 0,
      pending_question: false,
      latest: [],
    },
  ],
};

describe("live API", () => {
  it("loads /dashboard/api/live with no-store cache, AbortSignal, and parses running jobs and latest events", async () => {
    const controller = new AbortController();
    const fetcher = vi.fn().mockResolvedValue(response(200, { ...sampleLive, extra_field: "ignored" }));

    const result = await getLive(fetcher as typeof fetch, controller.signal);

    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/live", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
    expect(result).toEqual(sampleLive);
  });

  it("supports the options object with custom fetcher and signal", async () => {
    const controller = new AbortController();
    const fetcher = vi.fn().mockResolvedValue(response(200, sampleLive));

    const result = await getLive({ fetcher: fetcher as typeof fetch, signal: controller.signal });

    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/live", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
    expect(result).toEqual(sampleLive);
  });

  it("validates LiveSchema and rejects malformed payloads or HTTP errors", async () => {
    expect(LiveSchema.safeParse(sampleLive).success).toBe(true);
    expect(LiveSchema.safeParse({ ...sampleLive, jobs: [{ ...sampleLive.jobs[0], pending_question: "yes" }] }).success).toBe(false);
    expect(LiveSchema.safeParse({ ...sampleLive, jobs: [{ ...sampleLive.jobs[0], latest: [{ seq: "1", ts: null, kind: "a", text: "b" }] }] }).success).toBe(false);

    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(503, { error: "Refract daemon is unavailable.", code: "daemon_unavailable" }))
      .mockResolvedValueOnce(response(200, { generated_at: "2026-12-08T10:00:05Z" }));

    await expect(getLive(fetcher as typeof fetch)).rejects.toMatchObject({ name: "DashboardApiError", status: 503, code: "daemon_unavailable" });
    await expect(getLive(fetcher as typeof fetch)).rejects.toMatchObject({ name: "DashboardApiError", status: 200, code: "invalid_response" });
  });
});

describe("dismiss and visibility filters API", () => {
  it("parses dismissed on job summary and detail while keeping legacy payloads valid", () => {
    expect(JobSummarySchema.parse({ ...sampleJobSummary, dismissed: true }).dismissed).toBe(true);
    expect(JobSummarySchema.parse({ ...sampleJobSummary, dismissed: false }).dismissed).toBe(false);
    expect(JobSummarySchema.parse({ ...sampleJobSummary, dismissed: null }).dismissed).toBeNull();
    expect(JobSummarySchema.parse(sampleJobSummary).dismissed).toBeUndefined();

    expect(JobDetailSchema.parse({ ...sampleJobDetail, dismissed: true }).dismissed).toBe(true);
    expect(JobDetailSchema.parse(sampleJobDetail).dismissed).toBeUndefined();
  });

  it("passes show_dismissed and show_removed to /dashboard/api/jobs only when set", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { jobs: [], next_cursor: null, options: { states: [], projects: [], agents: [], targets: [] } }));
    await getJobs({ show_dismissed: "1", show_removed: "1" }, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenLastCalledWith("/dashboard/api/jobs?show_dismissed=1&show_removed=1", expect.objectContaining({ cache: "no-store" }));

    await getJobs({ show_dismissed: undefined, show_removed: undefined }, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenLastCalledWith("/dashboard/api/jobs", expect.objectContaining({ cache: "no-store" }));
  });

  it("posts dismiss state with CSRF headers, AbortSignal, and maps error responses", async () => {
    const controller = new AbortController();
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, { job_id: "a/b", dismissed: true }))
      .mockResolvedValueOnce(response(200, { job_id: "a/b", dismissed: false }))
      .mockResolvedValueOnce(response(409, { error: "Only failed, cancelled, or interrupted jobs can be dismissed.", code: "invalid_state" }))
      .mockResolvedValueOnce(response(404, { error: "Job not found", code: "unknown_job" }));

    await expect(dismissJob("a/b", true, fetcher as typeof fetch, controller.signal)).resolves.toEqual({ job_id: "a/b", dismissed: true });
    expect(fetcher).toHaveBeenNthCalledWith(
      1,
      "/dashboard/api/jobs/a%2Fb/dismiss",
      expect.objectContaining({
        method: "POST",
        headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ dismissed: true }),
        cache: "no-store",
        signal: controller.signal,
      }),
    );

    await expect(dismissJob("a/b", false, fetcher as typeof fetch)).resolves.toEqual({ job_id: "a/b", dismissed: false });
    await expect(dismissJob("a/b", true, fetcher as typeof fetch)).rejects.toMatchObject({ status: 409, code: "invalid_state" });
    await expect(dismissJob("missing", true, fetcher as typeof fetch)).rejects.toMatchObject({ status: 404, code: "unknown_job" });
  });

  it("posts a progress close with repo_root, updated_at, CSRF headers, and AbortSignal", async () => {
    const controller = new AbortController();
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, { closed: true }))
      .mockResolvedValueOnce(response(200, { closed: false }))
      .mockResolvedValueOnce(response(400, { error: "repo_root must be a non-empty string", code: "invalid_request" }));

    await expect(closeProgress("C:\\Work\\Repo", "2026-12-15T00:00:00+00:00", fetcher as typeof fetch, controller.signal)).resolves.toEqual({ closed: true });
    expect(fetcher).toHaveBeenNthCalledWith(
      1,
      "/dashboard/api/progress/close",
      expect.objectContaining({
        method: "POST",
        headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ repo_root: "C:\\Work\\Repo", updated_at: "2026-12-15T00:00:00+00:00" }),
        cache: "no-store",
        signal: controller.signal,
      }),
    );

    await expect(closeProgress("/work/a", "old", fetcher as typeof fetch)).resolves.toEqual({ closed: false });
    await expect(closeProgress("", "x", fetcher as typeof fetch)).rejects.toMatchObject({ status: 400, code: "invalid_request" });
  });
});

describe("session asks", () => {
  const questionItem = {
    id: "ask-1",
    kind: "question",
    session_id: "sess-1",
    cwd: "/repo/app",
    questions: [
      {
        question: "Which env?",
        header: "Env",
        options: [
          { label: "staging", description: "Safe" },
          { label: "prod", description: "" },
        ],
        multiSelect: false,
      },
    ],
    message: "",
    created_at: "2026-12-17T10:00:00Z",
    deadline_at: "2026-12-17T10:10:00Z",
  };
  const replyItem = { ...questionItem, id: "ask-2", kind: "reply", questions: [], message: "Which file should I edit?" };

  it("parses a list of question and reply asks", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { items: [questionItem, replyItem] }));
    const controller = new AbortController();
    const asks = await getSessionAsks(controller.signal, fetcher as typeof fetch);
    expect(asks.items.map((item) => item.kind)).toEqual(["question", "reply"]);
    expect(asks.items[0].questions[0].options[0]).toMatchObject({ label: "staging", description: "Safe" });
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/session-questions", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
  });

  it("parses permission asks without dropping their fields", () => {
    const permission = { ...replyItem, kind: "permission", request_id: "req-1", tool_name: "Bash", description: "Run command", input_preview: "<script>" };
    const result = SessionAsksSchema.parse({ items: [permission] });
    expect(result.items[0]).toMatchObject(permission);
    const { tool_name: _toolName, ...missingTool } = permission;
    expect(SessionAsksSchema.safeParse({ items: [missingTool] }).success).toBe(false);
  });

  it("rejects a list whose item has an unknown kind", async () => {
    expect(SessionAsksSchema.safeParse({ items: [{ ...questionItem, kind: "other" }] }).success).toBe(false);
    const fetcher = vi.fn().mockResolvedValue(response(200, { items: [{ ...questionItem, kind: "other" }] }));
    await expect(getSessionAsks(undefined, fetcher as typeof fetch)).rejects.toMatchObject({ code: "invalid_response" });
  });

  it("posts answers with the dashboard header and encodes the id", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { state: "answered" }));
    const body = { answers: { "Which env?": { labels: ["staging"], other: "" } } };
    await expect(answerSessionAsk("ask/1", body, fetcher as typeof fetch)).resolves.toEqual({ state: "answered" });
    expect(fetcher).toHaveBeenCalledWith(
      "/dashboard/api/session-questions/ask%2F1/answer",
      expect.objectContaining({ method: "POST", headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" }, body: JSON.stringify(body) }),
    );
  });

  it("posts a reply and maps HTTP 409 to a DashboardApiError with status 409", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(409, { error: "Session ask is closed", code: "ask_closed" }));
    await expect(answerSessionAsk("ask-2", { reply: "main.py" }, fetcher as typeof fetch)).rejects.toMatchObject({ status: 409, code: "ask_closed" });
    expect(JSON.parse(fetcher.mock.calls[0][1].body)).toEqual({ reply: "main.py" });
  });
});

describe("board API", () => {
  const detail = {
    board: {
      id: "b1",
      project: "/work/api",
      slug: "swarm",
      status: "active",
      current_phase: "bad",
      updated_at: "2026-12-19T10:00:00Z",
      revision: 1,
      state: { next_action: "Run phase 1" },
      phases: [],
      claims: { "1": ["src"] },
      created_at: "2026-12-19T10:00:00Z",
    },
    checkpoints: [],
    posts: [{ id: 1, phase: null, author_kind: "coordinator", author_job_id: null, kind: "prompt", body: "Plan", mentions: [], created_at: "2026-12-19T10:00:00Z" }],
    next_after: 1,
  };

  it("reads boards, one board, and a checkpoint diff from encoded URLs", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { boards: [{ ...detail.board, current_phase: 2 }] }));
    const list = await getBoards(undefined, fetcher as typeof fetch);
    expect(fetcher.mock.calls[0][0]).toBe("/dashboard/api/boards");
    expect(list.boards[0]).toMatchObject({ slug: "swarm", current_phase: 2 });

    fetcher.mockResolvedValue(response(200, detail));
    const board = await getBoard("a/b", undefined, fetcher as typeof fetch);
    expect(fetcher.mock.calls[1][0]).toBe("/dashboard/api/boards/a%2Fb?after=0&limit=500");
    expect(board.board.current_phase).toBeNull();
    expect(board.posts[0].kind).toBe("prompt");

    fetcher.mockResolvedValue(response(200, { changed: [{ path: "a.py", status: "modified", binary: false }], patch: "", truncated: false }));
    const diff = await getBoardDiff("b1", "c 1", "c&2", undefined, fetcher as typeof fetch);
    expect(fetcher.mock.calls[2][0]).toBe("/dashboard/api/boards/b1/diff?base=c+1&target=c%262");
    expect(fetcher.mock.calls[2][1]).toMatchObject({ cache: "no-store" });
    expect(diff.changed).toHaveLength(1);
  });

  it("follows next_after until a short page and keeps every post", async () => {
    const post = (id: number) => ({ ...detail.posts[0], id });
    const full = Array.from({ length: 500 }, (_, index) => post(index + 1));
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, { ...detail, posts: full, next_after: 500 }))
      .mockResolvedValueOnce(response(200, { ...detail, posts: [post(501)], next_after: 501 }));
    const board = await getBoard("b1", undefined, fetcher as typeof fetch);
    expect(fetcher.mock.calls.map((call) => call[0])).toEqual(["/dashboard/api/boards/b1?after=0&limit=500", "/dashboard/api/boards/b1?after=500&limit=500"]);
    expect(board.posts.map((item) => item.id)).toEqual([...full.map((item) => item.id), 501]);
    expect(board.next_after).toBe(501);
  });

  it("rejects a board payload without its posts", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { ...detail, posts: undefined }));
    await expect(getBoard("b1", undefined, fetcher as typeof fetch)).rejects.toMatchObject({ code: "invalid_response" });
  });

  const journal = {
    phase: {
      number: 2,
      title: "Tools",
      status: "running",
      summary: null,
      spec_status: "pass",
      quality_status: null,
      base_checkpoint: null,
      impl_checkpoint: null,
      impl_job: "host-1",
      review_job: null,
      files: ["src/tools.py"],
      depends_on: [1],
      claims: ["src/tools.py"],
      updated_at: "2026-12-19T10:00:00Z",
    },
    jobs: [
      {
        id: "host-1",
        agent: "worker",
        state: "running",
        target: "host",
        model: "sonnet",
        started_at: "2026-12-19T10:00:00Z",
        finished_at: null,
        tokens: { context_used: null, context_window: null, input: 5, output: 7, cache_read: null, cache_write: null },
      },
    ],
    posts: [
      {
        id: 3,
        phase: 2,
        kind: "result",
        author_kind: "coordinator",
        author_job_id: "host-1",
        mentions: [],
        created_at: "2026-12-19T10:05:00Z",
        size_bytes: 42,
        first_line: "Done",
      },
    ],
  };

  it("parses a phase journal and keeps null summary, statuses, target, model, and times", () => {
    const parsed = PhaseJournalSchema.parse(journal);
    expect(parsed.phase).toMatchObject({ number: 2, summary: null, spec_status: "pass", quality_status: null, impl_job: "host-1" });
    expect(parsed.jobs[0]).toMatchObject({ agent: "worker", finished_at: null, tokens: { input: 5, cache_read: null } });
    expect(parsed.posts[0]).toMatchObject({ kind: "result", size_bytes: 42, first_line: "Done" });
    expect(PhaseJournalSchema.safeParse({ ...journal, jobs: undefined }).success).toBe(false);
    expect(PhaseJournalSchema.safeParse({ ...journal, phase: { ...journal.phase, status: undefined } }).success).toBe(false);
  });

  it("reads a phase journal from the encoded route", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, journal));
    const controller = new AbortController();
    const result = await getPhaseJournal("a/b", 2, controller.signal, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/boards/a%2Fb/phases/2/journal", expect.objectContaining({ cache: "no-store", signal: controller.signal }));
    expect(result.jobs).toHaveLength(1);
    fetcher.mockResolvedValue(response(404, { error: "Phase does not exist on this board.", code: "not_found" }));
    await expect(getPhaseJournal("b1", 9, undefined, fetcher as typeof fetch)).rejects.toMatchObject({ status: 404, code: "not_found" });
    fetcher.mockResolvedValue(response(200, { ...journal, posts: undefined }));
    await expect(getPhaseJournal("b1", 2, undefined, fetcher as typeof fetch)).rejects.toMatchObject({ code: "invalid_response" });
  });
});

describe("dashboard login API", () => {
  const noBody = () => response(204, null, vi.fn().mockRejectedValue(new SyntaxError("Unexpected end of JSON input")));

  it("reads the session state from the session route", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { login_required: true, authenticated: false }));
    await expect(getSession(fetcher as typeof fetch)).resolves.toEqual({ login_required: true, authenticated: false });
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/session", expect.objectContaining({ cache: "no-store" }));
    expect(SessionSchema.safeParse({ login_required: false }).success).toBe(false);
    fetcher.mockResolvedValue(response(200, { login_required: true }));
    await expect(getSession(fetcher as typeof fetch)).rejects.toMatchObject({ code: "invalid_response" });
  });

  it("posts the token as JSON with the dashboard header and keeps it out of the URL", async () => {
    const fetcher = vi.fn().mockResolvedValue(noBody());
    await expect(login("s3cret-token", fetcher as typeof fetch)).resolves.toBeUndefined();
    const [url, init] = fetcher.mock.calls[0];
    expect(url).toBe("/dashboard/api/login");
    expect(init).toMatchObject({
      method: "POST",
      cache: "no-store",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ token: "s3cret-token" }),
    });
  });

  it("maps a 401 invalid_token login to DashboardApiError", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(401, { error: "Invalid token", code: "invalid_token" }));
    const error = await login("wrong", fetcher as typeof fetch).catch((e) => e);
    expect(error).toBeInstanceOf(DashboardApiError);
    expect(error).toMatchObject({ status: 401, code: "invalid_token", message: "Invalid token" });
  });

  it("posts logout with the dashboard header and accepts 204", async () => {
    const fetcher = vi.fn().mockResolvedValue(noBody());
    await expect(logout(fetcher as typeof fetch)).resolves.toBeUndefined();
    expect(fetcher).toHaveBeenCalledWith(
      "/dashboard/api/logout",
      expect.objectContaining({ method: "POST", headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" } }),
    );
  });

  it("maps a 401 login_required response from any route to DashboardApiError with that code", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(401, { error: "Login required", code: "login_required" }));
    const error = await getJobs({}, fetcher as typeof fetch).catch((e) => e);
    expect(error).toBeInstanceOf(DashboardApiError);
    expect(error).toMatchObject({ status: 401, code: "login_required" });
  });
});
