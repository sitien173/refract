import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DashboardApiError, type JobDetail, type JobPage, type Live, type Overview, type Quotas, type StatsDays, type StatsResponse, type TargetsResponse } from "../api";
import { createQueryWrapper } from "../test/query";
import { formatMiniAppError } from "./errors";
import { createTelegramFetcher, type MiniAppApi, TELEGRAM_INIT_DATA_HEADER } from "./fetcher";
import { MiniApp } from "./MiniApp";

const VALID_INIT_DATA = "query_id=AAHdF6IQ&user=%7B%22id%22%3A123%7D&auth_date=1700000000&hash=abc";

const fixtureOverview: Overview = {
  now: "2026-12-08T10:00:00+00:00",
  counts: { running: 1, queued: 2 },
  active: [
    {
      id: "job-run-1",
      state: "running",
      agent: "worker-implement",
      profile: "default",
      target: "codex-main",
      project_root: "/work/refract",
      created_at: "2026-12-08T09:50:00+00:00",
      started_at: "2026-12-08T09:51:00+00:00",
      attempt_seq: 1,
      attempt_started_at: "2026-12-08T09:51:00+00:00",
      timeout_s: 600,
      deadline_at: "2026-12-08T10:01:00+00:00",
      steps: { done: 1, total: 3, current: "Run tests" },
      pending_question: { question_id: "q-1", text: "Should we enable strict TLS?" },
    },
  ],
  recent_failures: {
    since: "2026-12-07T10:00:00+00:00",
    count: 1,
    jobs: [
      {
        id: "job-fail-1",
        agent: "code-review",
        target: "claude-main",
        failure_kind: "timeout",
        finished_at: "2026-12-08T09:30:00+00:00",
      },
    ],
  },
};

const fixtureLive: Live = {
  generated_at: "2026-12-08T10:00:05+00:00",
  counts: { running: 1, queued: 2 },
  jobs: [
    {
      id: "job-run-1",
      state: "running",
      agent: "worker-implement",
      profile: "default",
      target: "codex-main",
      model: "gpt-5",
      project_root: "/work/refract",
      started_at: "2026-12-08T09:51:00+00:00",
      updated_at: "2026-12-08T10:00:04+00:00",
      steps: [
        { title: "Inspect files", status: "done" },
        { title: "Run tests", status: "in_progress" },
        { title: "Build bundle", status: "pending" },
      ],
      events_committed: 14,
      pending_question: true,
      latest: [
        { seq: 11, ts: 1796724001000, kind: "assistant", text: "Line zero omitted" },
        { seq: 12, ts: 1796724002000, kind: "tool_use", text: "Running pnpm vitest" },
        { seq: 13, ts: 1796724003000, kind: "assistant", text: "3 tests passed" },
        { seq: 14, ts: 1796724004000, kind: "notice", text: "Waiting on user answer" },
      ],
    },
  ],
};

const fixtureJobsPage1: JobPage = {
  jobs: [
    {
      id: "job-run-1",
      state: "running",
      project_id: "p1",
      project_root: "/work/refract",
      agent: "worker-implement",
      profile: "default",
      target: "codex-main",
      session: "phase-4",
      from_job: "",
      failure_kind: null,
      created_at: "2026-12-08T09:50:00+00:00",
      updated_at: "2026-12-08T10:00:00+00:00",
    },
    {
      id: "job-fail-1",
      state: "failed",
      project_id: "p1",
      project_root: "/work/refract",
      agent: "code-review",
      profile: "default",
      target: "claude-main",
      session: null,
      from_job: "",
      failure_kind: "timeout",
      created_at: "2026-12-08T09:00:00+00:00",
      updated_at: "2026-12-08T09:30:00+00:00",
    },
  ],
  next_cursor: "cursor-page-2",
  options: {
    states: ["running", "queued", "succeeded", "failed"],
    projects: [{ id: "p1", root: "/work/refract" }],
    agents: ["worker-implement", "code-review"],
    targets: ["codex-main", "claude-main"],
  },
};

const fixtureJobsPage2: JobPage = {
  jobs: [
    {
      id: "job-ok-2",
      state: "succeeded",
      project_id: "p1",
      project_root: "/work/refract",
      agent: "adviser",
      profile: "default",
      target: "codex-main",
      session: null,
      from_job: "",
      failure_kind: null,
      created_at: "2026-12-08T08:00:00+00:00",
      updated_at: "2026-12-08T08:15:00+00:00",
    },
  ],
  next_cursor: null,
  options: fixtureJobsPage1.options,
};

const fixtureJobDetail: JobDetail = {
  id: "job-fail-1",
  state: "failed",
  project_id: "p1",
  project_root: "/work/refract",
  agent: "code-review",
  profile: "default",
  target: "claude-main",
  session: "review-4",
  from_job: "",
  failure_kind: "timeout",
  created_at: "2026-12-08T09:00:00+00:00",
  updated_at: "2026-12-08T09:30:00+00:00",
  started_at: "2026-12-08T09:01:00+00:00",
  finished_at: "2026-12-08T09:30:00+00:00",
  prompt: "Review the gateway authentication checks.",
  result: {
    text: "Partial review notes before timeout.",
    error: "Worker exceeded 600s deadline.",
    failure_kind: "timeout",
    model: "claude-sonnet-4",
    duration_ms: 600_000,
    tokens: { input: 1200, output: 300 },
  },
  pending_question: { question_id: "q-9", text: "Continue with fallback target?" },
  steps: [
    { title: "Read gateway", status: "done" },
    { title: "Verify headers", status: "failed" },
  ],
  attempts: [
    {
      seq: 1,
      reason: "initial",
      target: "claude-main",
      backend: "claude",
      model: "claude-sonnet-4",
      state: "failed",
      failure_kind: "timeout",
      started_at: "2026-12-08T09:01:00+00:00",
      finished_at: "2026-12-08T09:30:00+00:00",
      duration_ms: 600_000,
      replay_safe: true,
      tokens: { input: 1200, output: 300, cache_read: 400, cache_write: 50 },
    },
  ],
};

function makeFixtureStats(days: StatsDays): StatsResponse {
  return {
    days,
    work_delegated: {
      by_agent: { "worker-implement": { succeeded: days * 2, failed: 1 } },
      by_state: { succeeded: days * 2, failed: 1 },
      breakdown: [{ profile: "default", agent: "worker-implement", target: "codex-main", state: "succeeded", jobs: days * 2 }],
      worker_hours: days * 1.5,
      success_rate: (days * 2) / (days * 2 + 1),
      daily: { "2026-12-08": { succeeded: days * 2, failed: 1 } },
    },
    failover_saves: {
      skipped_targets: 2,
      retries: 1,
      attempts_by_reason: { initial: days * 2, retry: 1, fallback: 2 },
      unknown_skipped_targets: 0,
      unknown_attempts: 0,
    },
    tokens: {
      total: { input: 5000, uncached_input: 3000, output: 1200, cache_read: 2000, cache_write: 100, jobs: days * 2 + 1, cache_hit_ratio: 0.4 },
      by_backend: { codex: { input: 5000, uncached_input: 3000, output: 1200, cache_read: 2000, cache_write: 100, jobs: days * 2 + 1, cache_hit_ratio: 0.4 } },
      by_model: { "gpt-5": { input: 5000, uncached_input: 3000, output: 1200, cache_read: 2000, cache_write: 100, jobs: days * 2 + 1, cache_hit_ratio: 0.4 } },
      by_target: { "codex-main": { input: 5000, uncached_input: 3000, output: 1200, cache_read: 2000, cache_write: 100, jobs: days * 2 + 1, cache_hit_ratio: 0.4 } },
    },
  };
}

const fixtureQuotas: Quotas = {
  probing: false,
  providers: [
    {
      id: "claude",
      label: "Claude",
      status: "ok",
      stale: false,
      fetched_at: "2026-12-08T10:00:00+00:00",
      hint: null,
      windows: [{ id: "five_hour", label: "5h", used_percent: 42, window_minutes: 300, resets_at: "2026-12-08T14:00:00+00:00" }],
    },
    {
      id: "codex",
      label: "Codex",
      status: "no_login",
      stale: false,
      fetched_at: null,
      hint: "Run codex login once",
      windows: [],
    },
  ],
};

const fixtureTargets: TargetsResponse = {
  targets: [
    {
      id: "codex-main",
      model: "gpt-5",
      backend: "codex",
      max_concurrency: 4,
      active: 1,
      healthy: true,
      circuit_open_until: "",
      breaker_state: "closed",
      cooldown_s: 0,
      probing: false,
    },
    {
      id: "claude-backup",
      model: "claude-sonnet-4",
      backend: "claude",
      max_concurrency: 2,
      active: 0,
      healthy: false,
      circuit_open_until: "2026-12-08T10:15:00+00:00",
      breaker_state: "open",
      cooldown_s: 300,
      probing: true,
    },
  ],
  config: {
    attempted_at: "2026-12-08T09:59:00+00:00",
    successful_at: "2026-12-08T09:00:00+00:00",
    source_path: "/home/user/.refract/config.toml",
    modification_time: "2026-12-08T09:59:00+00:00",
    revision: "rev-2",
    valid: false,
    latest_error: "Invalid TOML at line 12",
    last_known_good_revision: "rev-1",
  },
};

function makeApi(overrides: Partial<MiniAppApi> = {}): MiniAppApi {
  return {
    getOverview: vi.fn().mockResolvedValue(fixtureOverview),
    getLive: vi.fn().mockResolvedValue(fixtureLive),
    getJobs: vi.fn().mockImplementation(async (filters = {}) => {
      if (filters.cursor === "cursor-page-2") return fixtureJobsPage2;
      if (filters.state === "failed") {
        return { ...fixtureJobsPage1, jobs: fixtureJobsPage1.jobs.filter((j) => j.state === "failed"), next_cursor: null };
      }
      return fixtureJobsPage1;
    }),
    getJob: vi.fn().mockResolvedValue(fixtureJobDetail),
    getStats: vi.fn().mockImplementation(async (days: StatsDays) => makeFixtureStats(days)),
    getQuotas: vi.fn().mockResolvedValue(fixtureQuotas),
    getTargets: vi.fn().mockResolvedValue(fixtureTargets),
    ...overrides,
  };
}

describe("mini app screens", () => {
  beforeEach(() => {
    window.history.replaceState({}, "", "/miniapp/");
  });

  afterEach(() => {
    vi.useRealTimers();
    delete window.Telegram;
  });

  it("renders Overview with counts, running workers with steps and last 3 output lines, pending questions, and recent failures", async () => {
    const api = makeApi();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    expect(await screen.findByText("Should we enable strict TLS?")).toBeInTheDocument();
    expect(screen.getByText("timeout")).toBeInTheDocument();
    expect(screen.getByText("Steps 1/3")).toBeInTheDocument();
    expect(screen.getByText("Running pnpm vitest")).toBeInTheDocument();
    expect(screen.getByText("3 tests passed")).toBeInTheDocument();
    expect(screen.getByText("Waiting on user answer")).toBeInTheDocument();
    expect(screen.queryByText("Line zero omitted")).not.toBeInTheDocument();
  });

  it("renders Jobs list with state filter and cursor paging", async () => {
    window.history.replaceState({}, "", "/miniapp/jobs");
    const api = makeApi();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    expect(await screen.findByText(/worker-implement/)).toBeInTheDocument();
    expect(screen.getByText(/code-review/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /load more/i }));
    expect(await screen.findByText(/adviser/)).toBeInTheDocument();
    expect(api.getJobs).toHaveBeenCalledWith(expect.objectContaining({ cursor: "cursor-page-2" }), expect.anything());

    fireEvent.click(screen.getByRole("button", { name: /^failed$/i }));
    await waitFor(() => {
      expect(api.getJobs).toHaveBeenCalledWith(expect.objectContaining({ state: "failed" }), expect.anything());
    });
    expect(screen.queryByText(/worker-implement/)).not.toBeInTheDocument();
  });

  it("renders read-only Job detail at /miniapp/jobs/<job_id> with prompt, result text and error, question, steps, and attempts", async () => {
    window.history.replaceState({}, "", "/miniapp/jobs/job-fail-1#tgWebAppData=ignored");
    const api = makeApi();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    expect(await screen.findByText("Review the gateway authentication checks.")).toBeInTheDocument();
    expect(screen.getByText("Partial review notes before timeout.")).toBeInTheDocument();
    expect(screen.getByText("Worker exceeded 600s deadline.")).toBeInTheDocument();
    expect(screen.getByText("Continue with fallback target?")).toBeInTheDocument();
    expect(screen.getByText("Steps 1/2")).toBeInTheDocument();
    expect(screen.getByText("Read gateway")).toBeInTheDocument();
    expect(screen.getByRole("table", { name: /job attempts/i })).toBeInTheDocument();

    expect(screen.queryByRole("button", { name: /cancel/i })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /retry/i })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /answer/i })).not.toBeInTheDocument();
    expect(screen.queryByText(/transcript/i)).not.toBeInTheDocument();
  });

  it("renders Usage screen with 1, 7, 30, 365 day windows and provider quotas", async () => {
    window.history.replaceState({}, "", "/miniapp/usage");
    const api = makeApi();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    expect(await screen.findByText("Claude")).toBeInTheDocument();
    expect(screen.getByText("42% used")).toBeInTheDocument();
    expect(screen.getByText("Codex")).toBeInTheDocument();
    expect(screen.getByText("Run codex login once")).toBeInTheDocument();
    expect(screen.getByText("gpt-5")).toBeInTheDocument();

    for (const [label, expectedDays] of [
      ["1 day", 1],
      ["30 days", 30],
      ["365 days", 365],
      ["7 days", 7],
    ] as const) {
      fireEvent.click(screen.getByRole("button", { name: label }));
      await waitFor(() => {
        expect(api.getStats).toHaveBeenCalledWith(expectedDays, expect.any(Number), expect.anything());
      });
    }
  });

  it("renders Targets screen with target health and config health", async () => {
    window.history.replaceState({}, "", "/miniapp/targets");
    const api = makeApi();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    expect(await screen.findByText("codex-main")).toBeInTheDocument();
    expect(screen.getByText("claude-backup")).toBeInTheDocument();
    expect(screen.getByText("Invalid TOML at line 12")).toBeInTheDocument();
    expect(screen.getByText(/2 targets, 1 healthy/i)).toBeInTheDocument();
    expect(screen.getByText(/Unhealthy/)).toBeInTheDocument();
    expect(screen.getByText(/Probing/)).toBeInTheDocument();
  });

  it("renders valid config state on Targets screen", async () => {
    window.history.replaceState({}, "", "/miniapp/targets");
    const api = makeApi({
      getTargets: vi.fn().mockResolvedValue({
        ...fixtureTargets,
        config: { ...fixtureTargets.config, valid: true, latest_error: "" },
      }),
    });
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    expect(await screen.findByText("Valid")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("switches screens through the tab bar and navigates between Jobs list and Job detail", async () => {
    const api = makeApi();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );

    const nav = await screen.findByRole("navigation", { name: /mini app navigation/i });
    fireEvent.click(within(nav).getByRole("link", { name: "Targets" }));
    expect(await screen.findByText("codex-main")).toBeInTheDocument();
    expect(window.location.pathname).toBe("/miniapp/targets");

    fireEvent.click(within(nav).getByRole("link", { name: "Usage" }));
    expect(await screen.findByText("42% used")).toBeInTheDocument();
    expect(window.location.pathname).toBe("/miniapp/usage");

    fireEvent.click(within(nav).getByRole("link", { name: "Jobs" }));
    const failedJobLink = await screen.findByRole("link", { name: /code-review/i });
    expect(window.location.pathname).toBe("/miniapp/jobs");

    fireEvent.click(failedJobLink);
    expect(await screen.findByText("Review the gateway authentication checks.")).toBeInTheDocument();
    expect(window.location.pathname).toBe("/miniapp/jobs/job-fail-1");

    fireEvent.click(screen.getByRole("button", { name: /^jobs$/i }));
    expect(await screen.findByRole("link", { name: /worker-implement/i })).toBeInTheDocument();
    expect(window.location.pathname).toBe("/miniapp/jobs");
  });

  it("sends X-Telegram-Init-Data via fetcher on Job detail and never calls /output", async () => {
    window.history.replaceState({}, "", "/miniapp/jobs/job-fail-1");
    const rawFetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: vi.fn().mockResolvedValue(fixtureJobDetail),
    } as unknown as Response);
    const telegramFetcher = createTelegramFetcher(() => VALID_INIT_DATA, rawFetch as typeof fetch);
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} fetcher={telegramFetcher} />
      </Wrapper>,
    );

    expect(await screen.findByText("Review the gateway authentication checks.")).toBeInTheDocument();
    expect(rawFetch).toHaveBeenCalledTimes(1);
    const [url, init] = rawFetch.mock.calls[0];
    expect(url).toBe("/dashboard/api/jobs/job-fail-1");
    expect(new Headers(init?.headers).get(TELEGRAM_INIT_DATA_HEADER)).toBe(VALID_INIT_DATA);
    expect(rawFetch.mock.calls.some(([calledUrl]) => String(calledUrl).includes("/output"))).toBe(false);
  });

  it("shows clear messages for HTTP 401, 403, 429, and 503", async () => {
    expect(formatMiniAppError(new DashboardApiError("Unauthorized", 401, "unauthorized"))).toMatch(/telegram/i);
    expect(formatMiniAppError(new DashboardApiError("Forbidden", 403, "forbidden"))).toMatch(/not authorized|access denied/i);
    expect(formatMiniAppError(new DashboardApiError("Too many requests", 429, "rate_limited"))).toMatch(/too many requests/i);
    expect(formatMiniAppError(new DashboardApiError("Unavailable", 503, "daemon_unavailable"))).toMatch(/daemon is not running/i);

    for (const [status, expectedPattern] of [
      [401, /reopen.*telegram/i],
      [403, /access denied/i],
      [429, /too many requests/i],
      [503, /daemon is not running/i],
    ] as const) {
      window.history.replaceState({}, "", "/miniapp/targets");
      const api = makeApi({
        getTargets: vi.fn().mockRejectedValue(new DashboardApiError("Error", status, "err")),
      });
      const Wrapper = createQueryWrapper();
      const { unmount } = render(
        <Wrapper>
          <MiniApp initData={VALID_INIT_DATA} api={api} />
        </Wrapper>,
      );

      expect(await screen.findByRole("alert")).toHaveTextContent(expectedPattern);
      unmount();
    }
  });

  it("bounds Jobs background refresh to at most one request per interval regardless of loaded page count", async () => {
    vi.useFakeTimers();
    window.history.replaceState({}, "", "/miniapp/jobs");

    const makePageJob = (id: string, agent: string) => ({
      ...fixtureJobsPage1.jobs[0],
      id,
      agent,
    });
    let page1Jobs = [makePageJob("job-p1", "page1-worker")];
    const pagesByCursor: Record<string, JobPage> = {
      "cursor-2": { jobs: [makePageJob("job-p2", "page2-worker")], next_cursor: "cursor-3", options: fixtureJobsPage1.options },
      "cursor-3": { jobs: [makePageJob("job-p3", "page3-worker")], next_cursor: "cursor-4", options: fixtureJobsPage1.options },
      "cursor-4": { jobs: [makePageJob("job-p4", "page4-worker")], next_cursor: null, options: fixtureJobsPage1.options },
    };

    const getJobs = vi.fn().mockImplementation(async (filters: Record<string, string | undefined> = {}) => {
      if (filters.cursor && pagesByCursor[filters.cursor]) {
        return pagesByCursor[filters.cursor];
      }
      return { jobs: page1Jobs, next_cursor: "cursor-2", options: fixtureJobsPage1.options };
    });
    const api = makeApi({ getJobs });
    const Wrapper = createQueryWrapper();

    const flush = async () => {
      await act(async () => {
        await Promise.resolve();
        await vi.advanceTimersByTimeAsync(0);
        await Promise.resolve();
      });
    };

    const { unmount } = render(
      <Wrapper>
        <MiniApp initData={VALID_INIT_DATA} api={api} />
      </Wrapper>,
    );
    await flush();
    expect(screen.getByText(/page1-worker/)).toBeInTheDocument();

    for (const expectedAgent of ["page2-worker", "page3-worker", "page4-worker"]) {
      fireEvent.click(screen.getByRole("button", { name: /load more/i }));
      await flush();
      expect(screen.getByText(new RegExp(expectedAgent))).toBeInTheDocument();
    }

    // 4 pages are now loaded (1 initial + 3 load-more clicks).
    expect(getJobs).toHaveBeenCalledTimes(4);
    getJobs.mockClear();

    page1Jobs = [makePageJob("job-p0", "fresh-page1-worker"), makePageJob("job-p1", "page1-worker")];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
    });

    expect(getJobs.mock.calls.length).toBeLessThanOrEqual(1);
    expect(getJobs).toHaveBeenCalledTimes(1);
    expect(getJobs.mock.calls[0]?.[0]).toEqual({});
    expect(screen.getByText(/fresh-page1-worker/)).toBeInTheDocument();
    expect(screen.getByText(/page4-worker/)).toBeInTheDocument();

    getJobs.mockClear();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
      await Promise.resolve();
    });

    expect(getJobs.mock.calls.length).toBeLessThanOrEqual(1);
    expect(getJobs).toHaveBeenCalledTimes(1);
    expect(getJobs.mock.calls[0]?.[0]).toEqual({});

    unmount();
  });
});
