import { act, createEvent, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  type CoordinatorProgress,
  DashboardApiError,
  type Overview,
  type OverviewActiveJob,
  type SessionAsk,
  type StatsResponse,
  type StatsSeriesBucket,
  type TargetsResponse,
  type TargetView,
} from "../api";
import { dashboardRowStorageKey } from "../components/dashboard/DashboardRow";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { OverviewView, type OverviewViewProps } from "./OverviewView";

const SERVER_NOW = "2026-12-08T10:00:00Z";
const CLIENT_5M_AHEAD = Date.parse("2026-12-08T10:05:00Z");

function makeActiveJob(overrides: Partial<OverviewActiveJob> = {}): OverviewActiveJob {
  return {
    id: "job-run-1",
    state: "running",
    agent: "worker-implement",
    profile: "base",
    target: "codex-main",
    project_root: "/repo/app",
    created_at: "2026-12-08T09:50:00Z",
    started_at: "2026-12-08T09:55:00Z",
    attempt_seq: 1,
    attempt_started_at: "2026-12-08T09:55:00Z",
    timeout_s: 600,
    deadline_at: "2026-12-08T10:03:00Z",
    steps: { done: 2, total: 5, current: "Run tests" },
    pending_question: null,
    ...overrides,
  };
}

function makeTarget(overrides: Partial<TargetView> = {}): TargetView {
  return {
    id: "codex-main",
    model: "gpt-5",
    backend: "codex",
    max_concurrency: 2,
    active: 1,
    healthy: true,
    circuit_open_until: "",
    breaker_state: "closed",
    cooldown_s: 0,
    probing: false,
    ...overrides,
  };
}

function makeTargetsResponse(overrides: Partial<TargetsResponse> = {}): TargetsResponse {
  return {
    targets: [
      makeTarget({ id: "claude-main", backend: "claude", model: "claude-sonnet", active: 0 }),
      makeTarget({ id: "codex-main", backend: "codex", model: "gpt-5", active: 1 }),
    ],
    config: {
      attempted_at: "2026-12-08T09:00:00Z",
      successful_at: "2026-12-08T09:00:00Z",
      source_path: "/etc/refract.toml",
      modification_time: "2026-12-08T09:00:00Z",
      revision: "rev-1",
      valid: true,
      latest_error: "",
      last_known_good_revision: "rev-1",
    },
    ...overrides,
  };
}

function makeBucket(startS: number, overrides: Partial<StatsSeriesBucket> = {}): StatsSeriesBucket {
  return {
    start_s: startS,
    jobs_finished_by_state: {},
    success_rate_by_target: {},
    mean_attempt_duration_ms_by_project: {},
    tokens_by_model: {},
    attempts_by_reason: {},
    ...overrides,
  };
}

const SERIES_T0 = Date.UTC(2026, 11, 6, 0, 0, 0) / 1000;

function makeSeries(): StatsSeriesBucket[] {
  return [
    makeBucket(SERIES_T0, {
      jobs_finished_by_state: { succeeded: 4, failed: 1 },
      success_rate_by_target: { "codex-main": 0.8 },
      mean_attempt_duration_ms_by_project: { "/work/refract": 65_000, "Removed worktrees": 20_000 },
      tokens_by_model: { "gpt-5": { total: 2000, cache_hit_ratio: 0.5 } },
      attempts_by_reason: { initial: 5, fallback: 1 },
    }),
    makeBucket(SERIES_T0 + 86_400, {
      jobs_finished_by_state: { succeeded: 4, failed: 1 },
      success_rate_by_target: { "codex-main": 0.8 },
      mean_attempt_duration_ms_by_project: { "/work/refract": 35_000 },
      tokens_by_model: { "gpt-5": { total: 3000, cache_hit_ratio: 0.7 } },
      attempts_by_reason: { initial: 5, retry: 1, resume: 1 },
    }),
  ];
}

const TOKEN_TOTALS = { input: 10_000, uncached_input: 4_000, output: 1_500, cache_read: 6_000, cache_write: 0, jobs: 10, cache_hit_ratio: 0.6 };

function makeStats(overrides: Partial<StatsResponse> = {}): StatsResponse {
  return {
    days: 7,
    bucket_s: 86_400,
    series: makeSeries(),
    work_delegated: {
      by_agent: { "worker-implement": { succeeded: 8, failed: 2 } },
      by_state: { succeeded: 8, failed: 2 },
      breakdown: [
        { profile: "base", agent: "worker-implement", target: "codex-main", state: "succeeded", jobs: 8 },
        { profile: "base", agent: "worker-implement", target: "codex-main", state: "failed", jobs: 2 },
      ],
      worker_hours: 1.5,
      success_rate: 0.8,
      daily: { "2026-12-08": { succeeded: 8, failed: 2 } },
    },
    failover_saves: {
      skipped_targets: 2,
      retries: 1,
      attempts_by_reason: { initial: 10, retry: 1, fallback: 2 },
      unknown_skipped_targets: 0,
      unknown_attempts: 0,
    },
    tokens: {
      total: TOKEN_TOTALS,
      by_backend: { codex: TOKEN_TOTALS },
      by_model: { "gpt-5": TOKEN_TOTALS },
      by_target: { "codex-main": TOKEN_TOTALS },
    },
    ...overrides,
  };
}

function makeOverview(overrides: Partial<Overview> = {}): Overview {
  return {
    now: SERVER_NOW,
    counts: { running: 1, queued: 1 },
    active: [
      makeActiveJob(),
      makeActiveJob({
        id: "job-queue-2",
        state: "queued",
        agent: "code-review",
        target: "",
        started_at: null,
        attempt_seq: null,
        attempt_started_at: null,
        timeout_s: 0,
        deadline_at: null,
        steps: null,
      }),
    ],
    recent_failures: {
      since: "2026-12-07T10:00:00Z",
      count: 0,
      jobs: [],
    },
    ...overrides,
  };
}

const NO_SESSION_ASKS = () => Promise.resolve({ items: [] });

function makeSessionAsk(overrides: Partial<SessionAsk> = {}): SessionAsk {
  return {
    id: "ask-1",
    kind: "question",
    session_id: "sess-1",
    cwd: "/repo/app",
    questions: [
      {
        question: "Which environment?",
        header: "Env",
        options: [
          { label: "staging", description: "Safe" },
          { label: "prod", description: "Live" },
        ],
        multiSelect: false,
      },
    ],
    message: "",
    created_at: "2026-12-08T09:59:00Z",
    deadline_at: "2026-12-08T10:09:00Z",
    ...overrides,
  };
}

function renderOverview(overrides: Partial<OverviewViewProps> = {}, queryClient = createTestQueryClient()) {
  const onNavigate = vi.fn();
  const onDaysChange = vi.fn();
  const props: OverviewViewProps = {
    overview: makeOverview(),
    overviewFetchedAt: CLIENT_5M_AHEAD,
    overviewLoading: false,
    overviewError: null,
    targets: makeTargetsResponse(),
    targetsLoading: false,
    targetsError: null,
    stats: makeStats(),
    statsLoading: false,
    statsError: null,
    days: 7,
    onDaysChange,
    onNavigate,
    nowMs: CLIENT_5M_AHEAD,
    loadSessionAsks: NO_SESSION_ASKS,
    ...overrides,
  };
  return { onNavigate, onDaysChange, queryClient, ...render(<OverviewView {...props} />, { wrapper: createQueryWrapper(queryClient) }) };
}

describe("OverviewView", () => {
  it("renders landmarks, heading order, status stat panels with counts, active table using server clock offset, targets, and row headings", () => {
    const { onNavigate } = renderOverview();

    const main = screen.getByRole("main");
    const headings = within(main).getAllByRole("heading");
    expect(headings[0]).toHaveProperty("tagName", "H1");
    expect(headings[0]).toHaveTextContent("Overview");
    const h2Texts = headings.filter((h) => h.tagName === "H2").map((h) => h.textContent);
    expect(h2Texts).toEqual(["Status", "Quotas", "Jobs", "Tokens", "Failover", "Sessions", "Targets"]);
    const h3Texts = headings.filter((h) => h.tagName === "H3").map((h) => h.textContent);
    expect(h3Texts).toContain("Now running");
    expect(h3Texts).toContain("Needs attention");
    expect(h3Texts).toContain("Target list");
    expect(h3Texts).toContain("Provider quotas");

    const summary = screen.getByRole("region", { name: "Status summary" });
    const tiles = within(summary).getAllByRole("link");
    expect(tiles).toHaveLength(3);

    // Every tile link has an accessible name including its count, neutral tone when healthy, and pressable classes.
    const [healthTile, needsYouTile, runningTile] = tiles;
    expect(healthTile).toHaveAttribute("data-tone", "neutral");
    expect(healthTile).toHaveAccessibleName(/Health.*Healthy.*0/i);
    expect(healthTile).toHaveAttribute("href", "#targets");
    expect(healthTile).toHaveClass("active:scale-[0.98]", "motion-reduce:active:scale-100");

    expect(needsYouTile).toHaveAttribute("data-tone", "neutral");
    expect(needsYouTile).toHaveAccessibleName(/Needs you.*Clear.*0/i);
    expect(needsYouTile).toHaveAttribute("href", "/dashboard/jobs?state=running");

    expect(runningTile).toHaveAttribute("data-tone", "neutral");
    expect(runningTile).toHaveAccessibleName(/Running.*1.*1 queued/i);
    expect(runningTile).toHaveAttribute("href", "/dashboard/jobs?state=running");

    expect(within(summary).getByRole("region", { name: "Success rate" })).toHaveTextContent("80.0%");
    expect(within(summary).getByRole("region", { name: "Jobs finished" })).toHaveTextContent("10");
    expect(within(summary).getByRole("region", { name: "Worker hours" })).toHaveTextContent("1.50");
    expect(within(summary).getByRole("region", { name: "Cache hit ratio" })).toHaveTextContent("60.0%");
    expect(within(summary).getByRole("region", { name: "Failover saves" })).toHaveTextContent("3");

    // Now running table uses server clock offset (client is 5m ahead, server deadline is 3m away -> 3m 00s left, NOT near timeout).
    const nowRunning = screen.getByRole("region", { name: "Now running" });
    const rows = within(nowRunning).getAllByRole("row");
    expect(rows).toHaveLength(3); // header + 2 active jobs
    const runningRow = rows[1];
    expect(within(runningRow).getByRole("link", { name: /job-run-1/ })).toHaveAttribute("href", "/dashboard/jobs/job-run-1");
    expect(runningRow).toHaveTextContent("worker-implement");
    expect(runningRow).toHaveTextContent("codex-main");
    expect(runningRow).toHaveTextContent("default");
    expect(runningRow).toHaveTextContent("5m 00s");
    expect(runningRow).toHaveTextContent("2/5");
    expect(runningRow).toHaveTextContent("Run tests");
    expect(runningRow).toHaveTextContent("3m 00s");
    expect(runningRow).not.toHaveTextContent("Near timeout");

    // Queued job with timeout_s 0 and null deadline shows no time left and no near-timeout flag.
    const queuedRow = rows[2];
    expect(within(queuedRow).getByRole("link", { name: /job-queue-2/ })).toHaveAttribute("href", "/dashboard/jobs/job-queue-2");
    expect(within(queuedRow).getByText("Queued")).toBeInTheDocument();
    expect(queuedRow).not.toHaveTextContent("Near timeout");

    // Needs attention is empty when there are no questions, near-timeout jobs, or recent failures.
    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    expect(within(needsAttention).getByText("Nothing needs you.")).toBeInTheDocument();

    // The Targets row lists each target in the table and has no link to a removed view.
    const targetsSection = screen.getByRole("region", { name: "Targets" });
    expect(
      within(within(targetsSection).getByRole("table", { name: "Targets" }))
        .getAllByRole("rowheader")
        .map((th) => th.textContent),
    ).toEqual(["claude-main", "codex-main"]);
    expect(within(targetsSection).queryByRole("link")).not.toBeInTheDocument();

    // Clicking links invokes onNavigate in-app; Ctrl+click lets the browser handle navigation.
    fireEvent.click(runningTile);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=running");

    onNavigate.mockClear();
    let defaultPreventedOnCtrl: boolean | null = null;
    const stopNav = (e: Event) => {
      defaultPreventedOnCtrl = e.defaultPrevented;
      e.preventDefault();
    };
    document.addEventListener("click", stopNav, { once: true });
    const ctrlClick = createEvent.click(runningTile, { button: 0, ctrlKey: true });
    fireEvent(runningTile, ctrlClick);
    expect(defaultPreventedOnCtrl).toBe(false);
    expect(onNavigate).not.toHaveBeenCalled();

    // Live data containers have no CSS animation classes.
    expect(main.querySelector("[class*='animate-']")).toBeNull();
  });

  it("shows provider quota cards as percent used in the Quotas row without a link to a removed view", () => {
    renderOverview({
      quotas: {
        probing: true,
        providers: [
          {
            id: "codex",
            label: "Codex",
            status: "ok",
            stale: false,
            fetched_at: "2026-12-08T10:00:00+00:00",
            hint: null,
            windows: [
              { id: "primary", label: "5h", used_percent: 0, window_minutes: 300, resets_at: null },
              { id: "secondary", label: "weekly", used_percent: 52, window_minutes: 10080, resets_at: null },
            ],
          },
        ],
      },
    });

    const row = screen.getByRole("region", { name: "Quotas" });
    const card = within(row).getByRole("region", { name: "Provider quotas" });
    const codex = within(card).getByRole("article", { name: "Codex quota" });
    expect(within(codex).getByText("0% used")).toBeInTheDocument();
    expect(within(codex).getByText("52% used")).toBeInTheDocument();
    expect(within(row).queryByRole("link")).not.toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Open Usage" })).not.toBeInTheDocument();
  });

  it("shows quota loading, initial error, and last-good refresh warning states in the Quotas row", () => {
    const quotas = { probing: true, providers: [{ id: "codex", label: "Codex", status: "ok" as const, stale: false, fetched_at: null, hint: null, windows: [] }] };
    const { unmount } = renderOverview({ quotasLoading: true });
    expect(within(screen.getByRole("region", { name: "Provider quotas" })).getByText("Loading quotas…")).toBeInTheDocument();
    unmount();

    const errored = renderOverview({ quotasError: "Quotas endpoint failed" });
    expect(within(screen.getByRole("region", { name: "Provider quotas" })).getByRole("alert")).toHaveTextContent("Quotas endpoint failed");
    errored.unmount();

    renderOverview({ quotas, quotasError: "Temporary outage" });
    const panel = screen.getByRole("region", { name: "Provider quotas" });
    expect(within(panel).getByRole("status")).toHaveTextContent("Showing last loaded quotas. Refreshing failed: Temporary outage");
    expect(within(panel).getByRole("article", { name: "Codex quota" })).toBeInTheDocument();
  });

  it("shows the empty state when no quota providers are configured", () => {
    renderOverview({ quotas: { probing: true, providers: [] } });
    expect(within(screen.getByRole("region", { name: "Quotas" })).getByText("No quota providers configured.")).toBeInTheDocument();
    expect(screen.queryByRole("article")).not.toBeInTheDocument();
  });

  it("renders a Refresh quotas button that calls onRefreshQuotas, stays focusable while refreshing, and announces the result", () => {
    const quotas = { probing: true, providers: [{ id: "codex", label: "Codex", status: "ok" as const, stale: false, fetched_at: null, hint: null, windows: [] }] };
    const onRefreshQuotas = vi.fn();
    const { rerender } = renderOverview({ quotas, onRefreshQuotas, quotasRefreshing: false });
    const panelOf = () => screen.getByRole("region", { name: "Provider quotas" });
    const rerenderWith = (extra: Partial<OverviewViewProps>) =>
      rerender(
        <OverviewView
          overview={makeOverview()}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          targets={makeTargetsResponse()}
          targetsLoading={false}
          targetsError={null}
          stats={makeStats()}
          statsLoading={false}
          statsError={null}
          days={7}
          onDaysChange={vi.fn()}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
          quotas={quotas}
          onRefreshQuotas={onRefreshQuotas}
          {...extra}
        />,
      );

    const button = within(panelOf()).getByRole("button", { name: "Refresh quotas" });
    expect(button).toBeEnabled();
    fireEvent.click(button);
    expect(onRefreshQuotas).toHaveBeenCalledTimes(1);

    rerenderWith({ quotasRefreshing: true });
    const pendingButton = within(panelOf()).getByRole("button", { name: "Refresh quotas" });
    expect(pendingButton).toBeEnabled();
    expect(pendingButton).toHaveAttribute("aria-disabled", "true");
    expect(screen.getByText("Refreshing quotas")).toHaveAttribute("aria-live", "polite");
    fireEvent.click(pendingButton);
    expect(onRefreshQuotas).toHaveBeenCalledTimes(1);

    rerenderWith({ quotasRefreshing: false });
    expect(within(panelOf()).getByRole("button", { name: "Refresh quotas" })).not.toHaveAttribute("aria-disabled");
    expect(screen.getByText("Quotas refreshed")).toHaveAttribute("aria-live", "polite");

    rerenderWith({ quotasRefreshing: true });
    rerenderWith({ quotasRefreshing: false, quotasError: "Probe failed" });
    expect(screen.queryByText("Quotas refreshed")).not.toBeInTheDocument();
  });

  it("turns the Needs you tile amber for pending questions and near-timeout jobs and links each to /dashboard/jobs/<id>", () => {
    const { onNavigate } = renderOverview({
      overview: makeOverview({
        counts: { running: 2, queued: 0 },
        active: [
          makeActiveJob({
            id: "job-ask",
            pending_question: { question_id: "q-1", text: "Deploy to staging?" },
            timeout_s: 600,
            deadline_at: "2026-12-08T10:05:00Z", // 50% left
          }),
          makeActiveJob({
            id: "job-tight",
            agent: "code-review",
            timeout_s: 300,
            deadline_at: "2026-12-08T10:01:00Z", // exact 20% left on server clock
          }),
        ],
      }),
    });

    const summary = screen.getByRole("region", { name: "Status summary" });
    const needsYouTile = within(summary).getAllByRole("link")[1];
    expect(needsYouTile).toHaveAttribute("data-tone", "warning");
    expect(needsYouTile).toHaveAccessibleName(/Needs you.*Action needed.*2/i);
    expect(needsYouTile).toHaveAttribute("href", "/dashboard/jobs/job-ask");

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    const questionLink = within(needsAttention).getByRole("link", { name: /Deploy to staging\?/ });
    expect(questionLink).toHaveAttribute("href", "/dashboard/jobs/job-ask");
    expect(questionLink).toHaveTextContent("Pending question");

    const timeoutLink = within(needsAttention).getByRole("link", { name: /job-tight/ });
    expect(timeoutLink).toHaveAttribute("href", "/dashboard/jobs/job-tight");
    expect(timeoutLink).toHaveTextContent("Near timeout");
    expect(timeoutLink).toHaveTextContent("1m 00s left");

    fireEvent.click(questionLink);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-ask");
  });

  it("turns the Health tile red for an unhealthy target and sorts unhealthy targets first", () => {
    renderOverview({
      targets: makeTargetsResponse({
        targets: [
          makeTarget({ id: "anthropic-ok", backend: "anthropic", healthy: true, breaker_state: "closed" }),
          makeTarget({ id: "codex-ok", backend: "codex", healthy: true, breaker_state: "closed" }),
          makeTarget({ id: "codex-bad", backend: "codex", healthy: false, breaker_state: "open" }),
        ],
      }),
    });

    const summary = screen.getByRole("region", { name: "Status summary" });
    const healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "error");
    expect(healthTile).toHaveAccessibleName(/Health.*Unhealthy targets.*1/i);
    expect(healthTile).toHaveAttribute("href", "#targets");

    const targetsSection = screen.getByRole("region", { name: "Targets" });
    const rowHeaders = within(within(targetsSection).getByRole("table", { name: "Targets" })).getAllByRole("rowheader");
    expect(rowHeaders.map((th) => th.textContent)).toEqual(["codex-bad", "anthropic-ok", "codex-ok"]);
    expect(rowHeaders[0].closest("tr")).toHaveAttribute("data-attention", "error");
  });

  it("turns the Health tile red and says Config not valid when daemon config is invalid", () => {
    renderOverview({
      targets: makeTargetsResponse({
        config: {
          ...makeTargetsResponse().config,
          valid: false,
          latest_error: "Broken TOML at line 4",
        },
      }),
    });

    const summary = screen.getByRole("region", { name: "Status summary" });
    const healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "error");
    expect(healthTile).toHaveTextContent("Config not valid");
    expect(healthTile).toHaveAttribute("href", "#targets");

    const targetsSection = screen.getByRole("region", { name: "Targets" });
    expect(within(within(targetsSection).getByRole("region", { name: "Configuration health" })).getByText("Not valid")).toBeInTheDocument();
    expect(within(targetsSection).getByRole("alert")).toHaveTextContent("Broken TOML at line 4");
  });

  it("turns the Health tile red for failures in the last 24 hours and links failures to /dashboard/jobs?state=failed and /dashboard/jobs/<id>", () => {
    const { onNavigate } = renderOverview({
      overview: makeOverview({
        recent_failures: {
          since: "2026-12-07T10:00:00Z",
          count: 12,
          jobs: [
            {
              id: "job-fail-1",
              agent: "worker-implement",
              target: "codex-main",
              failure_kind: "timeout",
              finished_at: "2026-12-08T09:45:00Z",
            },
          ],
        },
      }),
    });

    const summary = screen.getByRole("region", { name: "Status summary" });
    const healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "error");
    expect(healthTile).toHaveAccessibleName(/Health.*Recent failures.*12/i);
    expect(healthTile).toHaveAttribute("href", "/dashboard/jobs?state=failed");

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    const allFailuresLink = within(needsAttention).getByRole("link", { name: /12 failed in last 24h/i });
    expect(allFailuresLink).toHaveAttribute("href", "/dashboard/jobs?state=failed");

    const failJobLink = within(needsAttention).getByRole("link", { name: /job-fail-1/ });
    expect(failJobLink).toHaveAttribute("href", "/dashboard/jobs/job-fail-1");
    expect(failJobLink).toHaveTextContent("timeout");
    expect(failJobLink).toHaveTextContent("15 minutes ago");

    fireEvent.click(healthTile);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=failed");
  });

  it("renders plain-text empty states when idle, empty stats, and no targets exist", () => {
    renderOverview({
      overview: makeOverview({
        counts: { running: 0, queued: 0 },
        active: [],
        recent_failures: { since: "2026-12-07T10:00:00Z", count: 0, jobs: [] },
      }),
      targets: makeTargetsResponse({ targets: [] }),
      stats: makeStats({
        work_delegated: { by_agent: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
        failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
        tokens: {
          total: { input: 0, uncached_input: 0, output: 0, cache_read: 0, cache_write: 0, jobs: 0, cache_hit_ratio: 0 },
          by_backend: {},
          by_model: {},
          by_target: {},
        },
        series: [],
      }),
    });

    expect(screen.getByText("No jobs are running.")).toBeInTheDocument();
    expect(screen.getByText("Nothing needs you.")).toBeInTheDocument();
    expect(screen.getByText("No targets configured.")).toBeInTheDocument();
    const summary = screen.getByRole("region", { name: "Status summary" });
    expect(within(within(summary).getByRole("region", { name: "Success rate" })).getByText("No finished jobs")).toBeInTheDocument();
    expect(within(within(summary).getByRole("region", { name: "Cache hit ratio" })).getByText("No token data")).toBeInTheDocument();
  });

  it("renders loading states before initial data arrives", () => {
    renderOverview({
      overview: null,
      overviewLoading: true,
      targets: null,
      targetsLoading: true,
      stats: null,
      statsLoading: true,
    });

    expect(screen.getByText("Loading active jobs…")).toBeInTheDocument();
    expect(screen.getByText("Loading attention items…")).toBeInTheDocument();
    expect(screen.getByText("Loading targets…")).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Jobs finished by state" })).getByRole("status")).toHaveTextContent("Loading…");
    expect(within(screen.getByRole("region", { name: "Success rate" })).getByRole("status")).toHaveTextContent("Loading…");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows an error callout on a card whose first request fails while other cards stay usable, and shows Refresh failed while keeping last good data on later errors", () => {
    const { rerender } = renderOverview({
      targets: null,
      targetsError: "Targets backend unreachable",
    });

    const targetsSection = screen.getByRole("region", { name: "Targets" });
    const targetAlerts = within(targetsSection).getAllByRole("alert");
    expect(targetAlerts).toHaveLength(2);
    for (const alert of targetAlerts) expect(alert).toHaveTextContent("Targets backend unreachable");
    // Other cards still display data.
    expect(screen.getByRole("link", { name: /job-run-1/ })).toBeInTheDocument();
    expect(screen.getByRole("table", { name: "Jobs finished by state legend" })).toBeInTheDocument();

    // Refresh failed after a good load keeps last good data on every card.
    rerender(
      <OverviewView
        overview={makeOverview()}
        overviewFetchedAt={CLIENT_5M_AHEAD}
        overviewLoading={false}
        overviewError="Overview timeout"
        targets={makeTargetsResponse()}
        targetsLoading={false}
        targetsError="Targets timeout"
        stats={makeStats()}
        statsLoading={false}
        statsError="Stats timeout"
        days={7}
        onDaysChange={vi.fn()}
        onNavigate={vi.fn()}
        nowMs={CLIENT_5M_AHEAD}
      />,
    );

    const nowRunning = screen.getByRole("region", { name: "Now running" });
    expect(within(nowRunning).getByRole("alert")).toHaveTextContent("Refresh failed: Overview timeout");
    expect(within(nowRunning).getByRole("link", { name: /job-run-1/ })).toBeInTheDocument();

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    expect(within(needsAttention).getByRole("alert")).toHaveTextContent("Refresh failed: Overview timeout");

    const targetsCard = screen.getByRole("region", { name: "Targets" });
    for (const alert of within(targetsCard).getAllByRole("alert")) expect(alert).toHaveTextContent("Refresh failed: Targets timeout");
    expect(within(targetsCard).getByRole("rowheader", { name: "codex-main" })).toBeInTheDocument();

    const jobsPanel = screen.getByRole("region", { name: "Jobs finished by state" });
    expect(within(jobsPanel).getByRole("alert")).toHaveTextContent("Refresh failed: Stats timeout");
    expect(within(jobsPanel).getByRole("table", { name: "Jobs finished by state legend" })).toBeInTheDocument();
    const successPanel = within(screen.getByRole("region", { name: "Status summary" })).getByRole("region", { name: "Success rate" });
    expect(within(successPanel).getByRole("alert")).toHaveTextContent("Refresh failed: Stats timeout");
    expect(successPanel).toHaveTextContent("80.0%");
  });

  it("shows Checking or Unavailable instead of Healthy on the Health tile when targets are missing, while keeping red failure states", () => {
    const { rerender } = renderOverview({
      targets: null,
      targetsLoading: true,
      targetsError: null,
    });

    const summary = screen.getByRole("region", { name: "Status summary" });
    let healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "neutral");
    expect(healthTile).toHaveAccessibleName(/Health.*Checking/i);
    expect(healthTile).not.toHaveTextContent("Healthy");
    expect(healthTile).toHaveAttribute("href", "#targets");

    rerender(
      <OverviewView
        overview={makeOverview()}
        overviewFetchedAt={CLIENT_5M_AHEAD}
        overviewLoading={false}
        overviewError={null}
        targets={null}
        targetsLoading={false}
        targetsError="Targets backend unreachable"
        stats={makeStats()}
        statsLoading={false}
        statsError={null}
        days={7}
        onDaysChange={vi.fn()}
        onNavigate={vi.fn()}
        nowMs={CLIENT_5M_AHEAD}
      />,
    );

    healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "neutral");
    expect(healthTile).toHaveAccessibleName(/Health.*Unavailable/i);
    expect(healthTile).not.toHaveTextContent("Healthy");
    expect(healthTile).toHaveAttribute("href", "#targets");

    const overviewWithFailures = makeOverview({
      recent_failures: {
        since: "2026-12-07T10:00:00Z",
        count: 2,
        jobs: [
          {
            id: "job-fail-1",
            agent: "worker-implement",
            target: "codex-main",
            failure_kind: "timeout",
            finished_at: "2026-12-08T09:45:00Z",
          },
        ],
      },
    });

    rerender(
      <OverviewView
        overview={overviewWithFailures}
        overviewFetchedAt={CLIENT_5M_AHEAD}
        overviewLoading={false}
        overviewError={null}
        targets={null}
        targetsLoading={false}
        targetsError="Targets backend unreachable"
        stats={makeStats()}
        statsLoading={false}
        statsError={null}
        days={7}
        onDaysChange={vi.fn()}
        onNavigate={vi.fn()}
        nowMs={CLIENT_5M_AHEAD}
      />,
    );

    healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "error");
    expect(healthTile).toHaveAccessibleName(/Health.*Recent failures.*2/i);
    expect(healthTile).toHaveAttribute("href", "/dashboard/jobs?state=failed");
  });

  it("shows visible Running and Queued state text with decorative dots in the Now running table", () => {
    renderOverview();

    const nowRunning = screen.getByRole("region", { name: "Now running" });
    expect(within(nowRunning).getByRole("columnheader", { name: "State" })).toBeInTheDocument();

    const rows = within(nowRunning).getAllByRole("row");
    const runningRow = rows[1];
    const queuedRow = rows[2];

    const runningState = within(runningRow).getByText("Running");
    expect(runningState).toBeVisible();
    expect(runningState.previousElementSibling).toHaveAttribute("aria-hidden", "true");

    const queuedState = within(queuedRow).getByText("Queued");
    expect(queuedState).toBeVisible();
    expect(queuedState.previousElementSibling).toHaveAttribute("aria-hidden", "true");
  });

  it("renders the 7 rows with a time range picker in the header", () => {
    const { onDaysChange } = renderOverview({ days: 30, stats: makeStats({ days: 30 }) });

    for (const name of ["Status", "Jobs", "Tokens", "Failover", "Sessions", "Targets", "Quotas"]) {
      expect(screen.getByRole("region", { name })).toBeInTheDocument();
    }
    const picker = screen.getByRole("group", { name: "Time range" });
    expect(within(picker).getByRole("button", { name: "30 days" })).toHaveAttribute("aria-pressed", "true");
    expect(within(picker).getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(within(picker).getByRole("button", { name: "1 day" }));
    expect(onDaysChange).toHaveBeenCalledWith(1);
    expect(onDaysChange).toHaveBeenCalledTimes(1);
  });

  it("renders the 8 status stat panels and keeps the first three tile links", () => {
    renderOverview();
    const summary = screen.getByRole("region", { name: "Status summary" });
    for (const name of ["Health", "Needs you", "Running", "Success rate", "Jobs finished", "Worker hours", "Cache hit ratio", "Failover saves"]) {
      const panel = within(summary).queryByRole("region", { name }) ?? within(summary).getByRole("link", { name: new RegExp(`^${name}`) });
      expect(panel).toBeInTheDocument();
    }
    const links = within(summary).getAllByRole("link");
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["#targets", "/dashboard/jobs?state=running", "/dashboard/jobs?state=running"]);
    expect(within(within(summary).getByRole("region", { name: "Success rate" })).getByText("Last 7 days")).toBeInTheDocument();
  });

  it("renders the 4 time-series panels with legend tables and no duration chart or job breakdown table", () => {
    renderOverview();

    const jobs = screen.getByRole("region", { name: "Jobs" });
    for (const title of ["Jobs finished by state", "Success rate by target"]) {
      const panel = within(jobs).getByRole("region", { name: title });
      expect(within(panel).getByRole("table", { name: `${title} legend` })).toBeInTheDocument();
      expect(within(panel).getByRole("table", { name: `${title} data` })).toBeInTheDocument();
    }
    const states = within(within(jobs).getByRole("region", { name: "Jobs finished by state" })).getByRole("table", { name: "Jobs finished by state legend" });
    expect(within(states).getByRole("row", { name: /Succeeded/ })).toHaveTextContent("4");
    expect(within(jobs).queryByRole("region", { name: "Mean attempt duration by project" })).not.toBeInTheDocument();
    expect(within(jobs).queryByRole("table", { name: "Jobs by profile, agent, target, and state" })).not.toBeInTheDocument();

    const tokens = screen.getByRole("region", { name: "Tokens" });
    for (const title of ["Tokens by model", "Cache hit ratio by model"]) {
      const panels = within(tokens).getAllByRole("region", { name: title });
      expect(panels.length).toBeGreaterThan(0);
    }
    expect(within(tokens).getByRole("table", { name: "Tokens by model legend" })).toBeInTheDocument();
    expect(within(tokens).getByRole("table", { name: "Cache hit ratio by model legend" })).toBeInTheDocument();

    const failover = screen.getByRole("region", { name: "Failover" });
    const attempts = within(failover).getByRole("table", { name: "Attempts by reason legend" });
    expect(within(attempts).getByRole("row", { name: /Initial/ })).toBeInTheDocument();
    expect(within(attempts).getByRole("row", { name: /Fallback/ })).toBeInTheDocument();
    expect(within(attempts).getByRole("row", { name: /Resume/ })).toBeInTheDocument();
  });

  it("renders no token tables and shows failover saves by kind", () => {
    renderOverview();
    const tokens = screen.getByRole("region", { name: "Tokens" });
    expect(within(tokens).queryByRole("region", { name: "Tokens by model, backend, and target" })).not.toBeInTheDocument();
    for (const label of ["Tokens by model", "Tokens by backend", "Tokens by target"]) {
      expect(within(tokens).queryByRole("table", { name: label })).not.toBeInTheDocument();
    }

    const failover = screen.getByRole("region", { name: "Failover" });
    const kinds = within(failover).getByRole("region", { name: "Failover saves by kind" });
    expect(within(within(kinds).getByRole("region", { name: "Jobs saved by skipping a target" })).getByText("2")).toBeInTheDocument();
    expect(within(within(kinds).getByRole("region", { name: "Jobs saved by a same-target retry" })).getByText("1")).toBeInTheDocument();
  });

  describe("Sessions row", () => {
    const NEW_SESSIONS = {
      total: 7,
      unknown_attempts: 0,
      by_target: [{ target: "codex-main", backend: "codex", sessions: 7 }],
      by_agent: { "worker-review": 2, "worker-implement": 5, "worker-audit": 2 },
      by_project: { "/work/refract": 4, "/work/alpha": 3 },
    };
    const sessionsRow = () => screen.getByRole("region", { name: "Sessions" });
    const bodyRows = (name: string) => within(within(sessionsRow()).getByRole("table", { name })).getAllByRole("row").slice(1);

    it("shows the total, the by-target chart, and the agent and project tables sorted by count then key", () => {
      const series = makeSeries().map((bucket) => ({ ...bucket, new_sessions_by_target: { "codex-main": 3 }, new_sessions_unknown: 0 }));
      renderOverview({ stats: makeStats({ series, new_sessions: NEW_SESSIONS }) });

      const row = sessionsRow();
      expect(within(row).getByRole("region", { name: "New worker sessions" })).toHaveTextContent("7");
      expect(within(row).queryByText(/Unknown for/)).not.toBeInTheDocument();
      const chart = within(row).getByRole("region", { name: "New worker sessions by target" });
      expect(within(chart).getByRole("table", { name: "New worker sessions by target legend" })).toHaveTextContent("codex-main");
      expect(bodyRows("New worker sessions by agent").map((r) => r.textContent)).toEqual(["worker-implement5", "worker-audit2", "worker-review2"]);
      expect(bodyRows("New worker sessions by project").map((r) => r.textContent)).toEqual(["/work/refract4", "/work/alpha3"]);
    });

    it("shows the unknown note and no zero-only claim when only unknown data exists", () => {
      renderOverview({
        stats: makeStats({
          series: [],
          new_sessions: { total: 0, unknown_attempts: 4, by_target: [], by_agent: {}, by_project: {} },
        }),
      });
      const row = sessionsRow();
      expect(within(row).getByText("Unknown for 4 attempts (recorded before schema 7).")).toBeInTheDocument();
      expect(within(row).getByRole("region", { name: "New worker sessions" })).toHaveTextContent("0");
      expect(within(row).getAllByText("No new worker sessions in this range.")).toHaveLength(2);
    });

    it("shows empty states for an empty window", () => {
      renderOverview({ stats: makeStats({ series: [], new_sessions: { total: 0, unknown_attempts: 0, by_target: [], by_agent: {}, by_project: {} } }) });
      const row = sessionsRow();
      expect(within(row).getByRole("region", { name: "New worker sessions" })).toHaveTextContent("0");
      expect(within(row).queryByText(/Unknown for/)).not.toBeInTheDocument();
      expect(within(row).getAllByText("No new worker sessions in this range.")).toHaveLength(2);
      expect(within(row).queryByRole("table", { name: "New worker sessions by agent" })).not.toBeInTheDocument();
    });

    it("shows empty states and does not crash when the response has no new_sessions", () => {
      renderOverview({ stats: makeStats() });
      const row = sessionsRow();
      expect(within(row).getByRole("region", { name: "New worker sessions" })).toHaveTextContent("No session data");
      expect(within(row).getAllByText("No new worker sessions in this range.")).toHaveLength(2);
    });

    it("places the Sessions row directly after the Failover row", () => {
      renderOverview({ stats: makeStats({ new_sessions: NEW_SESSIONS }) });
      const rows = within(screen.getByRole("main"))
        .getAllByRole("heading", { level: 2 })
        .map((h) => h.textContent);
      expect(rows.indexOf("Sessions")).toBe(rows.indexOf("Failover") + 1);
    });
  });

  it("says in both token chart descriptions that the charts count tokens per attempt", () => {
    renderOverview();
    const tokens = screen.getByRole("region", { name: "Tokens" });
    const byModel = within(tokens).getByRole("region", { name: "Tokens by model" });
    const ratio = within(tokens).getByRole("region", { name: "Cache hit ratio by model" });
    for (const panel of [byModel, ratio]) {
      expect(panel).toHaveTextContent(/count tokens per attempt/i);
    }
  });

  it("labels old stats with their real range while a new range loads", () => {
    const { rerender } = renderOverview({ days: 30, stats: makeStats({ days: 7 }) });
    const summary = screen.getByRole("region", { name: "Status summary" });
    expect(within(within(summary).getByRole("region", { name: "Success rate" })).getByText("Last 7 days")).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Jobs finished by state" })).getByText("Last 7 days")).toBeInTheDocument();
    expect(screen.queryByText("Last 30 days")).not.toBeInTheDocument();
    expect(screen.getByRole("status", { name: "Stats range" })).toHaveTextContent("Loading 30 days");

    rerender(
      <OverviewView
        overview={makeOverview()}
        overviewFetchedAt={CLIENT_5M_AHEAD}
        overviewLoading={false}
        overviewError={null}
        targets={makeTargetsResponse()}
        targetsLoading={false}
        targetsError={null}
        stats={makeStats({ days: 30 })}
        statsLoading={false}
        statsError={null}
        days={30}
        onDaysChange={vi.fn()}
        onNavigate={vi.fn()}
        nowMs={CLIENT_5M_AHEAD}
      />,
    );
    expect(within(screen.getByRole("region", { name: "Jobs finished by state" })).getByText("Last 30 days")).toBeInTheDocument();
    expect(screen.queryByRole("status", { name: "Stats range" })).not.toBeInTheDocument();
  });

  it("shows No data in this window for a chart without values and tolerates stats without series", () => {
    const stats = makeStats();
    delete stats.series;
    delete stats.bucket_s;
    renderOverview({ stats });
    expect(within(screen.getByRole("region", { name: "Jobs finished by state" })).getByText("No data in this window")).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Attempts by reason" })).getByText("No data in this window")).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Status summary" })).getByRole("region", { name: "Jobs finished" })).toHaveTextContent("10");
  });

  it("shows the stats error on each stats panel when the first stats request fails", () => {
    renderOverview({ stats: null, statsError: "Stats offline" });
    expect(within(screen.getByRole("region", { name: "Jobs finished by state" })).getByRole("alert")).toHaveTextContent("Stats offline");
    expect(within(screen.getByRole("region", { name: "Jobs finished by state" })).getByRole("alert")).not.toHaveTextContent("Refresh failed");
    expect(within(screen.getByRole("region", { name: "Success rate" })).getByRole("alert")).toHaveTextContent("Stats offline");
  });

  it("keeps a closed row closed after the view mounts again", () => {
    window.localStorage.removeItem(dashboardRowStorageKey("jobs"));
    const first = renderOverview();
    const jobsRow = screen.getByRole("region", { name: "Jobs" });
    fireEvent.click(within(jobsRow).getByRole("button", { name: /Jobs/ }));
    expect(window.localStorage.getItem(dashboardRowStorageKey("jobs"))).toBe("closed");
    first.unmount();

    renderOverview();
    expect(within(screen.getByRole("region", { name: "Jobs" })).getByRole("button", { name: /Jobs/ })).toHaveAttribute("aria-expanded", "false");
    expect(within(screen.getByRole("region", { name: "Status" })).getByRole("button", { name: /Status/ })).toHaveAttribute("aria-expanded", "true");
    window.localStorage.removeItem(dashboardRowStorageKey("jobs"));
  });

  it("renders the Targets row with the configuration health panel and the 9-column target table in attention order", () => {
    renderOverview({
      targets: makeTargetsResponse({
        targets: [
          makeTarget({ id: "codex-ok", backend: "codex", healthy: true, breaker_state: "closed" }),
          makeTarget({ id: "codex-half", backend: "codex", healthy: true, breaker_state: "half_open", probing: true }),
          makeTarget({ id: "codex-down", backend: "codex", healthy: false, breaker_state: "closed" }),
        ],
      }),
    });

    const row = screen.getByRole("region", { name: "Targets" });
    const health = within(row).getByRole("region", { name: "Configuration health" });
    expect(health).toHaveTextContent("Valid");
    expect(health).toHaveTextContent("/etc/refract.toml");
    const table = within(row).getByRole("table", { name: "Targets" });
    expect(
      within(table)
        .getAllByRole("columnheader")
        .map((th) => th.textContent),
    ).toEqual(["Target", "Backend", "Model", "Health", "Breaker", "Active / Max", "Cooldown (s)", "Open until", "Probing"]);
    expect(
      within(table)
        .getAllByRole("rowheader")
        .map((th) => th.textContent),
    ).toEqual(["codex-down", "codex-half", "codex-ok"]);
    expect(within(row).getByText("3 targets, 2 healthy")).toBeInTheDocument();
    expect(table.querySelector("thead")).toHaveClass("sticky", "top-0");
  });

  it("wraps the Targets and Quotas rows in sections with the ids that the in-page links use", () => {
    renderOverview();
    const targetsAnchor = document.getElementById("targets");
    const quotasAnchor = document.getElementById("quotas");
    expect(targetsAnchor).toContainElement(screen.getByRole("region", { name: "Targets" }));
    expect(quotasAnchor).toContainElement(screen.getByRole("region", { name: "Quotas" }));
  });

  it("lets the browser follow the Health tile link to the Targets row instead of calling onNavigate", () => {
    const { onNavigate } = renderOverview();
    const healthTile = within(screen.getByRole("region", { name: "Status summary" })).getAllByRole("link")[0];
    let defaultPrevented: boolean | null = null;
    document.addEventListener(
      "click",
      (e) => {
        defaultPrevented = e.defaultPrevented;
        e.preventDefault();
      },
      { once: true },
    );
    fireEvent.click(healthTile);
    expect(defaultPrevented).toBe(false);
    expect(onNavigate).not.toHaveBeenCalled();
  });

  describe("stats edge cases moved from the Insights view", () => {
    const totalsOf = (overrides: Partial<typeof TOKEN_TOTALS>) => ({ ...TOKEN_TOTALS, ...overrides });
    const statsWithTokens = (total: typeof TOKEN_TOTALS) =>
      makeStats({ tokens: { total, by_backend: { codex: total }, by_model: { "gpt-5": total }, by_target: { "codex-main": total } } });
    const summaryPanel = (name: string) => within(screen.getByRole("region", { name: "Status summary" })).getByRole("region", { name });

    it("shows No finished jobs when only cancelled jobs finished and No token data when only output tokens exist", () => {
      const outputOnly = totalsOf({ input: 0, uncached_input: 0, output: 50, cache_read: 0, cache_hit_ratio: 0, jobs: 3 });
      renderOverview({
        stats: makeStats({
          work_delegated: {
            by_agent: { consult: { cancelled: 3 } },
            by_state: { cancelled: 3 },
            breakdown: [{ profile: "default", agent: "consult", target: "t1", state: "cancelled", jobs: 3 }],
            worker_hours: 0,
            success_rate: 0,
            daily: {},
          },
          tokens: { total: outputOnly, by_backend: { unassigned: outputOnly }, by_model: { unassigned: outputOnly }, by_target: { unassigned: outputOnly } },
        }),
      });
      expect(summaryPanel("Jobs finished")).toHaveTextContent("3");
      expect(summaryPanel("Success rate")).toHaveTextContent("No finished jobs");
      expect(summaryPanel("Cache hit ratio")).toHaveTextContent("No token data");
    });

    it("shows 0.0% cache hit ratio when input tokens exist with zero cache reads", () => {
      renderOverview({ stats: statsWithTokens(totalsOf({ input: 500, uncached_input: 500, output: 100, cache_read: 0, jobs: 1, cache_hit_ratio: 0 })) });
      expect(summaryPanel("Cache hit ratio")).toHaveTextContent("0.0%");
    });

    it("shows the cache hit ratio instead of No token data when input tokens are positive with zero uncached_input and cache_read", () => {
      renderOverview({ stats: statsWithTokens(totalsOf({ input: 500, uncached_input: 0, output: 100, cache_read: 0, jobs: 1, cache_hit_ratio: 0 })) });
      expect(summaryPanel("Cache hit ratio")).toHaveTextContent("0.0%");
      expect(summaryPanel("Cache hit ratio")).not.toHaveTextContent("No token data");
    });

    it("uses Python tie-to-even rounding for worker hours, success rate, and cache hit ratio", () => {
      const base = makeStats();
      renderOverview({
        stats: makeStats({
          work_delegated: { ...base.work_delegated, worker_hours: 0.125, success_rate: 0.0625 },
          tokens: { ...base.tokens, total: totalsOf({ input: 1600, uncached_input: 1500, cache_read: 100, jobs: 1, cache_hit_ratio: 0.0625 }) },
        }),
      });
      expect(within(summaryPanel("Worker hours")).getByText("0.12")).toBeInTheDocument();
      expect(summaryPanel("Success rate")).toHaveTextContent("6.2%");
      expect(summaryPanel("Cache hit ratio")).toHaveTextContent("6.2%");
    });

    it("shows a note for unknown failover counts and hides it when zero", () => {
      const base = makeStats();
      const { unmount } = renderOverview({
        stats: makeStats({ failover_saves: { ...base.failover_saves, skipped_targets: 4, retries: 2, unknown_skipped_targets: 1, unknown_attempts: 3 } }),
      });
      expect(summaryPanel("Failover saves")).toHaveTextContent("6");
      const kinds = screen.getByRole("region", { name: "Failover saves by kind" });
      expect(within(kinds).getByRole("region", { name: "Jobs saved by skipping a target" })).toHaveTextContent("4");
      expect(within(kinds).getByRole("region", { name: "Jobs saved by a same-target retry" })).toHaveTextContent("2");
      expect(screen.getByText("Unknown for 1 job (skipped targets) and 3 jobs (attempts).")).toBeInTheDocument();
      unmount();

      renderOverview();
      expect(screen.queryByText(/Unknown for/)).not.toBeInTheDocument();
    });
  });

  describe("anchor", () => {
    const scrolled = () => vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(() => {});

    it("scrolls the named section into view once the overview data has loaded, and once per navigation", () => {
      const spy = scrolled();
      const { rerender, onNavigate } = renderOverview({ statsLoading: true, anchor: { id: "quotas", seq: 1 } });
      expect(spy).not.toHaveBeenCalled();

      const props = {
        overview: makeOverview(),
        overviewLoading: false,
        overviewError: null,
        targets: makeTargetsResponse(),
        targetsLoading: false,
        targetsError: null,
        stats: makeStats(),
        statsLoading: false,
        statsError: null,
        days: 7 as const,
        onDaysChange: vi.fn(),
        onNavigate,
      };
      rerender(<OverviewView {...props} anchor={{ id: "quotas", seq: 1 }} />);
      expect(spy).toHaveBeenCalledTimes(1);
      expect(spy.mock.contexts[0]).toBe(document.getElementById("quotas"));

      rerender(<OverviewView {...props} anchor={{ id: "quotas", seq: 1 }} nowMs={CLIENT_5M_AHEAD + 1000} />);
      expect(spy).toHaveBeenCalledTimes(1);

      rerender(<OverviewView {...props} anchor={{ id: "quotas", seq: 2 }} />);
      expect(spy).toHaveBeenCalledTimes(2);
      spy.mockRestore();
    });

    it("does not scroll without an anchor or for an id that names no section", () => {
      const spy = scrolled();
      renderOverview();
      renderOverview({ anchor: { id: "missing", seq: 1 } });
      expect(spy).not.toHaveBeenCalled();
      spy.mockRestore();
    });
  });

  describe("coordinator progress", () => {
    const snapshot = (overrides: Partial<CoordinatorProgress> = {}): CoordinatorProgress => ({
      repo_root: "/work/alpha",
      title: "Alpha rollout",
      steps: [
        { title: "Prep", status: "done" },
        { title: "Deploy", status: "in_progress" },
        { title: "Verify", status: "pending" },
      ],
      first_seen_at: "2026-12-08T09:55:00Z",
      updated_at: "2026-12-08T09:58:00Z",
      finished_at: null,
      branch: "feat/alpha",
      ...overrides,
    });

    const renderProgress = (coordinator_progress: CoordinatorProgress[], active: OverviewActiveJob[]) =>
      renderOverview({ overview: makeOverview({ coordinator_progress, active }) });

    const alphaJob = (overrides: Partial<OverviewActiveJob> = {}) => makeActiveJob({ project_root: "/work/alpha", ...overrides });

    const nowRunning = () => screen.getByRole("region", { name: "Now running" });

    it("has no Coordinator progress region and renders one group per snapshot inside Now running, in order, even with no matching job", () => {
      const { rerender } = renderProgress([], [makeActiveJob()]);
      expect(screen.queryByRole("region", { name: "Coordinator progress" })).not.toBeInTheDocument();
      expect(within(nowRunning()).queryByRole("article")).not.toBeInTheDocument();

      rerender(
        <OverviewView
          overview={makeOverview({
            coordinator_progress: [snapshot(), snapshot({ repo_root: "/work/beta", title: "Beta audit", branch: null, steps: [{ title: "Audit", status: "pending" }] })],
            active: [makeActiveJob({ project_root: "/elsewhere" })],
          })}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          targets={makeTargetsResponse()}
          targetsLoading={false}
          targetsError={null}
          stats={makeStats()}
          statsLoading={false}
          statsError={null}
          days={7}
          onDaysChange={vi.fn()}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );

      expect(screen.queryByRole("region", { name: "Coordinator progress" })).not.toBeInTheDocument();
      const cards = within(nowRunning()).getAllByRole("article");
      expect(cards).toHaveLength(2);
      expect(cards[0]).toHaveTextContent("Alpha rollout");
      expect(within(cards[0]).getByTitle("/work/alpha")).toHaveTextContent("/work/alpha");
      expect(within(cards[0]).getByText("/work/")).toBeInTheDocument();
      expect(within(cards[0]).getByText("alpha")).toBeInTheDocument();
      expect(within(cards[0]).getByTestId("coordinator-branch")).toHaveTextContent("feat/alpha");
      expect(within(cards[0]).getByTestId("coordinator-elapsed")).toHaveTextContent("5m 00s");
      expect(within(cards[1]).getByTestId("coordinator-elapsed")).toHaveTextContent("5m 00s");
      expect(within(cards[1]).queryByTestId("coordinator-branch")).toBeNull();
      expect(cards[0]).toHaveTextContent("1/3");
      expect(within(cards[0]).getByRole("region", { name: "Alpha rollout steps" })).toBeInTheDocument();
      expect(cards[1]).toHaveTextContent("Beta audit");
      expect(cards[1]).toHaveTextContent("0/1");
      expect(within(cards[0]).queryByRole("table")).not.toBeInTheDocument();
    });

    describe("elapsed clock", () => {
      afterEach(() => {
        vi.useRealTimers();
      });

      const renderLive = (coordinator_progress: CoordinatorProgress[]) => {
        vi.useFakeTimers({ now: Date.parse(SERVER_NOW), toFake: ["setInterval", "clearInterval", "Date"] });
        return renderOverview({
          overview: makeOverview({ coordinator_progress, active: [] }),
          overviewFetchedAt: Date.parse(SERVER_NOW),
          nowMs: undefined,
        });
      };
      const elapsed = () => within(nowRunning()).getByTestId("coordinator-elapsed");

      it("ticks every second for an unfinished run when no job is active", () => {
        renderLive([snapshot({ first_seen_at: "2026-12-08T09:59:50Z" })]);
        expect(elapsed()).toHaveTextContent("10s");
        act(() => {
          vi.advanceTimersByTime(3000);
        });
        expect(elapsed()).toHaveTextContent("13s");
      });

      it("keeps a finished run fixed at finished_at minus first_seen_at and starts no clock", () => {
        // The 30 s session asks refetch interval is a timer too, so look only for the 1 s clock interval.
        vi.useFakeTimers({ now: Date.parse(SERVER_NOW), toFake: ["setInterval", "clearInterval", "Date"] });
        const setIntervalSpy = vi.spyOn(globalThis, "setInterval");
        renderOverview({
          overview: makeOverview({ coordinator_progress: [snapshot({ first_seen_at: "2026-12-08T09:59:40Z", finished_at: "2026-12-08T10:00:00Z" })], active: [] }),
          overviewFetchedAt: Date.parse(SERVER_NOW),
          nowMs: undefined,
        });
        expect(elapsed()).toHaveTextContent("20s");
        expect(setIntervalSpy.mock.calls.filter((call) => call[1] === 1000)).toHaveLength(0);
        act(() => {
          vi.advanceTimersByTime(5000);
        });
        expect(elapsed()).toHaveTextContent("20s");
      });
    });

    it("nests a matched job under the in_progress step with the same cells as a flat row", () => {
      renderProgress([snapshot()], [alphaJob({ id: "job-nested", effective_reasoning: "high", deadline_at: "2026-12-08T10:01:00Z" })]);

      const steps = within(nowRunning()).getByRole("region", { name: "Alpha rollout steps" });
      const items = within(steps)
        .getAllByRole("listitem")
        .filter((li) => li.hasAttribute("data-status"));
      expect(within(items[0]).queryByRole("table")).not.toBeInTheDocument();
      expect(within(items[2]).queryByRole("table")).not.toBeInTheDocument();
      const nested = within(items[1]).getByRole("table", { name: "Deploy jobs" });
      const cells = within(within(nested).getAllByRole("row").at(-1) as HTMLElement).getAllByRole("cell");
      expect(cells.map((cell) => cell.textContent)).toEqual(["job-nested", "Running", "worker-implement", "codex-main", "high", "5m 00s", "2/5 Run tests", "1m 00s Near timeout"]);
      expect(within(nested).getByRole("link", { name: "job-nested" })).toHaveAttribute("href", "/dashboard/jobs/job-nested");
      expect(within(nowRunning()).queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
    });

    it("collapses the nested jobs table from its Jobs summary and keeps the state when the anchor step moves", () => {
      const job = alphaJob({ id: "job-nested" });
      const { rerender } = renderProgress([snapshot()], [job]);
      const jobsDetails = () => screen.getByText("Jobs 1", { selector: "summary span" }).closest("details") as HTMLDetailsElement;
      expect(jobsDetails().open).toBe(true);

      act(() => {
        jobsDetails().open = false;
        fireEvent(jobsDetails(), new Event("toggle"));
      });

      const moved = snapshot({
        steps: [
          { title: "Prep", status: "done" },
          { title: "Deploy", status: "done" },
          { title: "Verify", status: "in_progress" },
        ],
      });
      rerender(
        <OverviewView
          overview={makeOverview({ coordinator_progress: [moved], active: [job] })}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          targets={makeTargetsResponse()}
          targetsLoading={false}
          targetsError={null}
          stats={makeStats()}
          statsLoading={false}
          statsError={null}
          days={7}
          onDaysChange={vi.fn()}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );
      expect(jobsDetails().open).toBe(false);
      expect(within(jobsDetails()).getByRole("table", { name: "Verify jobs", hidden: true })).toBeInTheDocument();

      act(() => {
        jobsDetails().open = true;
        fireEvent(jobsDetails(), new Event("toggle"));
      });
      expect(jobsDetails().open).toBe(true);
    });

    it("shows a Close button only with onCloseProgress, passes the snapshot, and reports a failed close", async () => {
      const { unmount } = renderProgress([snapshot()], []);
      expect(screen.queryByRole("button", { name: "Close Alpha rollout" })).toBeNull();
      unmount();

      const onCloseProgress = vi.fn().mockResolvedValueOnce({ closed: true }).mockRejectedValueOnce(new Error("Daemon unavailable"));
      renderOverview({ overview: makeOverview({ coordinator_progress: [snapshot()], active: [] }), onCloseProgress });

      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Close Alpha rollout" }));
      });
      expect(onCloseProgress).toHaveBeenCalledWith(snapshot());
      expect(within(nowRunning()).queryByRole("alert")).toBeNull();

      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Close Alpha rollout" }));
      });
      expect(within(nowRunning()).getByRole("alert")).toHaveTextContent("Daemon unavailable");
    });

    it("shows visible column headings in the nested job table", () => {
      renderProgress([snapshot()], [alphaJob({ id: "job-nested" })]);
      const nested = screen.getByRole("table", { name: "Deploy jobs" });
      const thead = nested.querySelector("thead") as HTMLElement;
      expect(thead).not.toHaveClass("sr-only");
      expect(
        within(thead)
          .getAllByRole("columnheader")
          .map((th) => th.textContent),
      ).toEqual(["Job", "State", "Agent", "Target", "Reasoning", "Elapsed", "Steps", "Left"]);
    });

    it("navigates through onNavigate when a nested job link is clicked", () => {
      const { onNavigate } = renderProgress([snapshot()], [alphaJob({ id: "job-nested" })]);
      fireEvent.click(within(screen.getByRole("table", { name: "Deploy jobs" })).getByRole("link", { name: "job-nested" }));
      expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-nested");
    });

    it("falls back to the first pending step when no step is in_progress", () => {
      renderProgress(
        [
          snapshot({
            steps: [
              { title: "Prep", status: "done" },
              { title: "Deploy", status: "pending" },
              { title: "Verify", status: "pending" },
            ],
          }),
        ],
        [alphaJob({ id: "job-nested" })],
      );
      const items = within(screen.getByRole("region", { name: "Alpha rollout steps" }))
        .getAllByRole("listitem")
        .filter((li) => li.hasAttribute("data-status"));
      expect(within(items[1]).getByRole("table", { name: "Deploy jobs" })).toBeInTheDocument();
      expect(within(nowRunning()).getAllByRole("table")).toHaveLength(1);
    });

    it("keeps jobs in the flat table when the snapshot has no in_progress or pending step", () => {
      renderProgress(
        [
          snapshot({
            steps: [
              { title: "Prep", status: "done" },
              { title: "Deploy", status: "failed" },
            ],
          }),
        ],
        [alphaJob({ id: "job-flat" })],
      );
      const flat = within(nowRunning()).getByRole("table", { name: "Now running jobs" });
      expect(within(flat).getByRole("link", { name: "job-flat" })).toBeInTheDocument();
      expect(within(screen.getByRole("region", { name: "Alpha rollout steps" })).queryByRole("table")).not.toBeInTheDocument();
    });

    describe("wave placement", () => {
      const wave = (overrides: Partial<CoordinatorProgress> = {}) =>
        snapshot({
          main_repo_root: "/work/alpha",
          steps: [
            { title: "Phase 3: Hook", status: "done" },
            { title: "Phase 4: API", status: "in_progress" },
            { title: "Phase 5: UI", status: "in_progress" },
            { title: "Phase 6: Docs", status: "in_progress" },
          ],
          ...overrides,
        });
      const worktreeJob = (id: string, phase: string, overrides: Partial<OverviewActiveJob> = {}) =>
        makeActiveJob({ id, project_root: `/work/alpha/.worktrees/${phase}`, repo_root: "/work/alpha", branch: `refract/plan/${phase}`, ...overrides });
      const tableIds = (name: string) =>
        within(within(nowRunning()).getByRole("table", { name }))
          .getAllByRole("link")
          .map((link) => link.textContent);

      it("places each wave worktree job under the step of its phase in one card", () => {
        renderProgress([wave()], [worktreeJob("job-p4", "phase-04"), worktreeJob("job-p5", "phase-05"), worktreeJob("job-p6", "phase-06")]);
        expect(within(nowRunning()).getAllByRole("article")).toHaveLength(1);
        expect(tableIds("Phase 4: API jobs")).toEqual(["job-p4"]);
        expect(tableIds("Phase 5: UI jobs")).toEqual(["job-p5"]);
        expect(tableIds("Phase 6: Docs jobs")).toEqual(["job-p6"]);
        expect(within(nowRunning()).queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
        expect(within(nowRunning()).queryByRole("table", { name: "Alpha rollout jobs" })).not.toBeInTheDocument();
      });

      it("puts a job without a matching phase branch in the card-level table when several steps are in progress", () => {
        renderProgress([wave()], [alphaJob({ id: "job-main", repo_root: "/work/alpha", branch: "feat/alpha" }), worktreeJob("job-p7", "phase-07")]);
        const card = within(nowRunning()).getByRole("article");
        expect(within(card).getByRole("table", { name: "Alpha rollout jobs" })).toBeInTheDocument();
        expect(tableIds("Alpha rollout jobs")).toEqual(["job-main", "job-p7"]);
        expect(within(within(card).getByRole("region", { name: "Alpha rollout steps" })).queryByRole("table")).not.toBeInTheDocument();
        expect(within(nowRunning()).queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
      });

      it("does not match Phase 1 to a Phase 10 step", () => {
        renderProgress(
          [
            wave({
              steps: [
                { title: "Phase 10: Late", status: "in_progress" },
                { title: "Phase 11: Later", status: "in_progress" },
              ],
            }),
          ],
          [worktreeJob("job-p1", "phase-01"), worktreeJob("job-p10", "phase-10")],
        );
        expect(tableIds("Phase 10: Late jobs")).toEqual(["job-p10"]);
        expect(tableIds("Alpha rollout jobs")).toEqual(["job-p1"]);
      });

      it("prefers the card with the same project root over the repository fallback", () => {
        renderProgress(
          [wave(), wave({ repo_root: "/work/alpha/.worktrees/phase-05", title: "Worktree plan", steps: [{ title: "Build", status: "in_progress" }] })],
          [worktreeJob("job-p5", "phase-05"), worktreeJob("job-p4", "phase-04")],
        );
        expect(tableIds("Build jobs")).toEqual(["job-p5"]);
        expect(tableIds("Phase 4: API jobs")).toEqual(["job-p4"]);
      });

      it("collapses one wave jobs table without collapsing the other tables of the card", () => {
        renderProgress([wave()], [worktreeJob("job-p4", "phase-04"), worktreeJob("job-p5", "phase-05"), alphaJob({ id: "job-main", repo_root: "/work/alpha" })]);
        const details = (name: string) => within(nowRunning()).getByRole("table", { name, hidden: true }).closest("details") as HTMLDetailsElement;
        const p4 = details("Phase 4: API jobs");
        act(() => {
          p4.open = false;
          fireEvent(p4, new Event("toggle"));
        });
        expect(details("Phase 4: API jobs").open).toBe(false);
        expect(details("Phase 5: UI jobs").open).toBe(true);
        expect(details("Alpha rollout jobs").open).toBe(true);
      });

      it("never matches a null repository root to a null main repository root", () => {
        renderProgress([wave({ main_repo_root: null })], [worktreeJob("job-null", "phase-04", { repo_root: null })]);
        expect(tableIds("Now running jobs")).toEqual(["job-null"]);
        expect(within(nowRunning()).queryByRole("table", { name: "Phase 4: API jobs" })).not.toBeInTheDocument();
      });
    });

    it("shows unmatched and null-root jobs in the flat table and hides it when every job is nested", () => {
      renderProgress(
        [snapshot()],
        [alphaJob({ id: "job-nested" }), makeActiveJob({ id: "job-other", project_root: "/work/other" }), makeActiveJob({ id: "job-null", project_root: null })],
      );
      const flat = within(nowRunning()).getByRole("table", { name: "Now running jobs" });
      const flatIds = within(flat)
        .getAllByRole("link")
        .map((link) => link.textContent);
      expect(flatIds).toEqual(["job-other", "job-null"]);
      expect(within(screen.getByRole("table", { name: "Deploy jobs" })).getByRole("link", { name: "job-nested" })).toBeInTheDocument();
    });

    it("hides the flat table when every job is nested", () => {
      renderProgress([snapshot()], [alphaJob({ id: "job-nested" })]);
      expect(screen.queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
    });

    it("matches paths while ignoring a trailing slash and backslashes", () => {
      renderProgress([snapshot({ repo_root: "C:/work/alpha" })], [makeActiveJob({ id: "job-win", project_root: "C:\\work\\alpha\\" })]);
      expect(within(screen.getByRole("table", { name: "Deploy jobs" })).getByRole("link", { name: "job-win" })).toBeInTheDocument();
      expect(screen.queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
    });

    it("shows No jobs are running only when there are no jobs and no snapshots", () => {
      const { rerender } = renderProgress([snapshot()], []);
      expect(screen.queryByText("No jobs are running.")).not.toBeInTheDocument();
      expect(screen.getByRole("article", { name: "Alpha rollout" })).toBeInTheDocument();
      expect(within(nowRunning()).queryByRole("table")).not.toBeInTheDocument();

      rerender(
        <OverviewView
          overview={makeOverview({ coordinator_progress: [], active: [] })}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          targets={makeTargetsResponse()}
          targetsLoading={false}
          targetsError={null}
          stats={makeStats()}
          statsLoading={false}
          statsError={null}
          days={7}
          onDaysChange={vi.fn()}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );
      expect(screen.getByText("No jobs are running.")).toBeInTheDocument();
    });

    it("renders the Reasoning column in Now running with effective_reasoning or default", () => {
      renderOverview({
        overview: makeOverview({
          active: [
            makeActiveJob({ id: "job-high", effective_reasoning: "high" }),
            makeActiveJob({ id: "job-empty", effective_reasoning: "" }),
            makeActiveJob({ id: "job-queued", state: "queued", started_at: null, effective_reasoning: undefined }),
          ],
        }),
      });
      const table = within(screen.getByRole("region", { name: "Now running" })).getByRole("table", { name: "Now running jobs" });
      const headers = within(table)
        .getAllByRole("columnheader")
        .map((th) => th.textContent);
      expect(headers).toContain("Reasoning");
      const reasoningIndex = headers.indexOf("Reasoning");
      const rows = within(table).getAllByRole("row");
      expect(within(rows[1]).getAllByRole("cell")[reasoningIndex]).toHaveTextContent("high");
      expect(within(rows[2]).getAllByRole("cell")[reasoningIndex]).toHaveTextContent("default");
      expect(within(rows[3]).getAllByRole("cell")[reasoningIndex]).toHaveTextContent("default");
    });
  });

  describe("session asks", { timeout: 20_000 }, () => {
    it("shows a session question card in Needs attention, counts it in the Needs you tile, and keeps the job question", async () => {
      renderOverview({
        loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }),
        overview: makeOverview({
          active: [makeActiveJob({ id: "job-ask", pending_question: { question_id: "q-1", text: "Deploy?" }, deadline_at: "2026-12-08T10:30:00Z", timeout_s: 3600 })],
        }),
      });

      const needsAttention = screen.getByRole("region", { name: "Needs attention" });
      expect(await within(needsAttention).findByRole("group", { name: /Which environment\?/ })).toBeInTheDocument();
      expect(within(needsAttention).getByRole("link", { name: /Deploy\?/ })).toBeInTheDocument();
      expect(within(needsAttention).queryByText("Nothing needs you.")).toBeNull();

      const tile = within(screen.getByRole("region", { name: "Status summary" })).getAllByRole("link")[1];
      expect(tile).toHaveAccessibleName(/Needs you.*Action needed.*2/i);
      expect(tile).toHaveTextContent("2 questions · 0 near timeout");
    });

    it("turns the Needs you tile amber for a session ask alone and links it to the Needs attention card", async () => {
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }) });

      await screen.findByRole("group", { name: /Which environment\?/ });
      const tile = within(screen.getByRole("region", { name: "Status summary" })).getAllByRole("link")[1];
      expect(tile).toHaveAttribute("data-tone", "warning");
      expect(tile).toHaveAccessibleName(/Needs you.*Action needed.*1/i);
      expect(tile).toHaveAttribute("href", "#needs-attention-heading");
    });

    it("shows and answers a session ask when the overview failed to load", async () => {
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ overview: null, overviewError: "Overview failed", loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }), answerSessionAsk });

      const needsAttention = screen.getByRole("region", { name: "Needs attention" });
      fireEvent.click(await within(needsAttention).findByRole("radio", { name: /prod/ }));
      fireEvent.click(within(needsAttention).getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which environment?": { labels: ["prod"], other: "" } } }));
      expect(within(needsAttention).queryByText("Nothing needs you.")).toBeNull();
    });

    it("answers a single-choice question and sends the label", async () => {
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }), answerSessionAsk });

      fireEvent.click(await screen.findByRole("radio", { name: /prod/ }));
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which environment?": { labels: ["prod"], other: "" } } }));
    });

    it("answers a multi-choice question and sends every checked label", async () => {
      const ask = makeSessionAsk({ questions: [{ question: "Which checks?", options: [{ label: "lint" }, { label: "unit" }, { label: "e2e" }], multiSelect: true }] });
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [ask] }), answerSessionAsk });

      fireEvent.click(await screen.findByRole("checkbox", { name: "lint" }));
      fireEvent.click(screen.getByRole("checkbox", { name: "unit" }));
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which checks?": { labels: ["lint", "unit"], other: "" } } }));
    });

    it("answers with Other text", async () => {
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }), answerSessionAsk });

      fireEvent.change(await screen.findByRole("textbox", { name: /Other answer for Which environment\?/ }), { target: { value: "canary" } });
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which environment?": { labels: [], other: "canary" } } }));
    });

    it("shows a reply request with a text area and sends the reply", async () => {
      const ask = makeSessionAsk({ id: "ask-2", kind: "reply", questions: [], message: "Which file should I edit?" });
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [ask] }), answerSessionAsk });

      expect(await screen.findByText("Which file should I edit?")).toBeInTheDocument();
      fireEvent.change(screen.getByRole("textbox", { name: "Reply" }), { target: { value: "main.py" } });
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-2", { reply: "main.py" }));
    });

    it("shows Answered elsewhere when the server answers 409", async () => {
      let items = [makeSessionAsk()];
      const loadSessionAsks = vi.fn(() => Promise.resolve({ items }));
      const answerSessionAsk = vi.fn(() => {
        items = [];
        return Promise.reject(new DashboardApiError("Session ask is closed", 409, "ask_closed"));
      });
      renderOverview({ loadSessionAsks, answerSessionAsk });

      fireEvent.click(await screen.findByRole("radio", { name: /staging/ }));
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      expect(await screen.findByText("Answered elsewhere")).toBeInTheDocument();
      await waitFor(() => expect(loadSessionAsks).toHaveBeenCalledTimes(2));
      expect(screen.queryByRole("group", { name: /Which environment\?/ })).toBeNull();
    });

    it("refreshes the cards when the session-asks query is invalidated, as the session_question event does", async () => {
      let items: SessionAsk[] = [];
      const loadSessionAsks = vi.fn(() => Promise.resolve({ items }));
      const { queryClient } = renderOverview({ loadSessionAsks });
      await waitFor(() => expect(loadSessionAsks).toHaveBeenCalledTimes(1));
      expect(screen.queryByRole("group", { name: /Which environment\?/ })).toBeNull();

      items = [makeSessionAsk()];
      await act(async () => {
        await queryClient.invalidateQueries({ queryKey: ["session-asks"] });
      });

      expect(await screen.findByRole("group", { name: /Which environment\?/ })).toBeInTheDocument();
      expect(loadSessionAsks).toHaveBeenCalledTimes(2);
    });
  });
});
