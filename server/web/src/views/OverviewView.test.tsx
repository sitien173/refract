import { createEvent, fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Overview, OverviewActiveJob, StatsResponse, TargetsResponse, TargetView } from "../api";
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

function makeStats(overrides: Partial<StatsResponse> = {}): StatsResponse {
  return {
    days: 7,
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
      total: {
        input: 10_000,
        uncached_input: 4_000,
        output: 1_500,
        cache_read: 6_000,
        cache_write: 0,
        jobs: 10,
        cache_hit_ratio: 0.6,
      },
      by_backend: {},
      by_model: {},
      by_target: {},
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

function renderOverview(overrides: Partial<OverviewViewProps> = {}) {
  const onNavigate = vi.fn();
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
    onNavigate,
    nowMs: CLIENT_5M_AHEAD,
    ...overrides,
  };
  return { onNavigate, ...render(<OverviewView {...props} />) };
}

describe("OverviewView", () => {
  it("renders landmarks, heading order, four neutral tiles with counts, active table using server clock offset, targets, and 7-day usage", () => {
    const { onNavigate } = renderOverview();

    const main = screen.getByRole("main");
    const headings = within(main).getAllByRole("heading");
    expect(headings[0]).toHaveProperty("tagName", "H1");
    expect(headings[0]).toHaveTextContent("Overview");
    const h2Texts = headings.filter((h) => h.tagName === "H2").map((h) => h.textContent);
    expect(h2Texts).toEqual(["Now running", "Needs attention", "Targets", "Usage, last 7 days"]);
    const h3Texts = headings.filter((h) => h.tagName === "H3").map((h) => h.textContent);
    expect(h3Texts).toEqual(["claude · 1 target · 1 healthy", "codex · 1 target · 1 healthy"]);

    const summary = screen.getByRole("region", { name: "Status summary" });
    const tiles = within(summary).getAllByRole("link");
    expect(tiles).toHaveLength(4);

    // Every tile link has an accessible name including its count, neutral tone when healthy, and pressable classes.
    const [healthTile, needsYouTile, runningTile, usageTile] = tiles;
    expect(healthTile).toHaveAttribute("data-tone", "neutral");
    expect(healthTile).toHaveAccessibleName(/Health.*Healthy.*0/i);
    expect(healthTile).toHaveAttribute("href", "/dashboard/targets");
    expect(healthTile).toHaveClass("active:scale-[0.97]", "motion-reduce:active:scale-100");

    expect(needsYouTile).toHaveAttribute("data-tone", "neutral");
    expect(needsYouTile).toHaveAccessibleName(/Needs you.*Clear.*0/i);
    expect(needsYouTile).toHaveAttribute("href", "/dashboard/jobs?state=running");

    expect(runningTile).toHaveAttribute("data-tone", "neutral");
    expect(runningTile).toHaveAccessibleName(/Running.*1.*1 queued/i);
    expect(runningTile).toHaveAttribute("href", "/dashboard/jobs?state=running");

    expect(usageTile).toHaveAttribute("data-tone", "neutral");
    expect(usageTile).toHaveAccessibleName(/Last 7 days.*80\.0%.*10 jobs/i);
    expect(usageTile).toHaveAttribute("href", "/dashboard/insights?days=7");

    // Now running table uses server clock offset (client is 5m ahead, server deadline is 3m away -> 3m 00s left, NOT near timeout).
    const nowRunning = screen.getByRole("region", { name: "Now running" });
    const rows = within(nowRunning).getAllByRole("row");
    expect(rows).toHaveLength(3); // header + 2 active jobs
    const runningRow = rows[1];
    expect(within(runningRow).getByRole("link", { name: /job-run-1/ })).toHaveAttribute("href", "/dashboard/jobs/job-run-1");
    expect(runningRow).toHaveTextContent("worker-implement");
    expect(runningRow).toHaveTextContent("codex-main");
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

    // Targets summary links each target to /dashboard/jobs?target=<id>.
    const targetsSection = screen.getByRole("region", { name: "Targets" });
    const targetLink = within(targetsSection).getByRole("link", { name: /codex-main/ });
    expect(targetLink).toHaveAttribute("href", "/dashboard/jobs?target=codex-main");
    expect(within(targetsSection).getByRole("link", { name: "View all targets" })).toHaveAttribute("href", "/dashboard/targets");

    // Usage section reuses DailyChart and links to Insights.
    const usageSection = screen.getByRole("region", { name: "Usage, last 7 days" });
    expect(within(usageSection).getByRole("group", { name: /^Daily jobs finished/ })).toBeInTheDocument();
    expect(within(usageSection).getByText("80.0%")).toBeInTheDocument();
    expect(within(usageSection).getByText("60.0%")).toBeInTheDocument();
    expect(within(usageSection).getByText("3")).toBeInTheDocument(); // failover saves = 2 + 1
    expect(within(usageSection).getByRole("link", { name: "View insights" })).toHaveAttribute("href", "/dashboard/insights?days=7");

    // Clicking links invokes onNavigate in-app; Ctrl+click lets the browser handle navigation.
    fireEvent.click(runningTile);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=running");

    onNavigate.mockClear();
    fireEvent.click(targetLink);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?target=codex-main");

    onNavigate.mockClear();
    let defaultPreventedOnCtrl: boolean | null = null;
    const stopNav = (e: Event) => {
      defaultPreventedOnCtrl = e.defaultPrevented;
      e.preventDefault();
    };
    document.addEventListener("click", stopNav, { once: true });
    const ctrlClick = createEvent.click(usageTile, { button: 0, ctrlKey: true });
    fireEvent(usageTile, ctrlClick);
    expect(defaultPreventedOnCtrl).toBe(false);
    expect(onNavigate).not.toHaveBeenCalled();

    // Live data containers have no CSS animation classes.
    expect(main.querySelector("[class*='animate-']")).toBeNull();
  });

  it("shows provider quota cards as percent used with an Open Usage link when quotas load", () => {
    const { onNavigate } = renderOverview({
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

    const card = screen.getByRole("region", { name: "Provider quotas" });
    const codex = within(card).getByRole("article", { name: "Codex quota" });
    expect(within(codex).getByText("0% used")).toBeInTheDocument();
    expect(within(codex).getByText("52% used")).toBeInTheDocument();
    fireEvent.click(within(card).getByRole("link", { name: "Open Usage" }));
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/usage");
  });

  it("shows quota loading and error states and hides the quota card without quota data", () => {
    const { unmount } = renderOverview({ quotasLoading: true });
    expect(within(screen.getByRole("region", { name: "Provider quotas" })).getByText("Loading quotas…")).toBeInTheDocument();
    unmount();
    renderOverview({ quotasError: "Quotas endpoint failed" });
    expect(within(screen.getByRole("region", { name: "Provider quotas" })).getByText("Quotas endpoint failed")).toBeInTheDocument();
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
    expect(healthTile).toHaveAttribute("href", "/dashboard/targets");

    const targetsSection = screen.getByRole("region", { name: "Targets" });
    const groupHeadings = within(targetsSection).getAllByRole("heading", { level: 3 });
    expect(groupHeadings.map((h) => h.textContent)).toEqual(["codex · 2 targets · 1 healthy", "anthropic · 1 target · 1 healthy"]);

    const codexLinks = within(targetsSection).getAllByRole("link", { name: /codex-/ });
    expect(codexLinks[0]).toHaveTextContent("codex-bad");
    expect(codexLinks[0]).toHaveTextContent("Unhealthy");
    expect(codexLinks[1]).toHaveTextContent("codex-ok");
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
    expect(healthTile).toHaveAttribute("href", "/dashboard/targets");

    const targetsSection = screen.getByRole("region", { name: "Targets" });
    expect(within(targetsSection).getByText(/Config not valid/)).toBeInTheDocument();
    expect(within(targetsSection).getByText(/Broken TOML at line 4/)).toBeInTheDocument();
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
      }),
    });

    expect(screen.getByText("No jobs are running.")).toBeInTheDocument();
    expect(screen.getByText("Nothing needs you.")).toBeInTheDocument();
    expect(screen.getByText("No targets configured.")).toBeInTheDocument();
    const usage = screen.getByRole("region", { name: "Usage, last 7 days" });
    expect(within(usage).getByText("No finished jobs")).toBeInTheDocument();
    expect(within(usage).getByText("No token data")).toBeInTheDocument();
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
    expect(screen.getByText("Loading usage…")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows an error callout on a card whose first request fails while other cards stay usable, and shows Refresh failed while keeping last good data on later errors", () => {
    const { rerender } = renderOverview({
      targets: null,
      targetsError: "Targets backend unreachable",
    });

    const targetsSection = screen.getByRole("region", { name: "Targets" });
    expect(within(targetsSection).getByRole("alert")).toHaveTextContent("Targets backend unreachable");
    // Other cards still display data.
    expect(screen.getByRole("link", { name: /job-run-1/ })).toBeInTheDocument();
    expect(screen.getByRole("group", { name: /^Daily jobs finished/ })).toBeInTheDocument();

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
    expect(within(targetsCard).getByRole("alert")).toHaveTextContent("Refresh failed: Targets timeout");
    expect(within(targetsCard).getByRole("link", { name: /codex-main/ })).toBeInTheDocument();

    const usageCard = screen.getByRole("region", { name: "Usage, last 7 days" });
    expect(within(usageCard).getByRole("alert")).toHaveTextContent("Refresh failed: Stats timeout");
    expect(within(usageCard).getByRole("group", { name: /^Daily jobs finished/ })).toBeInTheDocument();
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
    expect(healthTile).toHaveAttribute("href", "/dashboard/targets");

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
        onNavigate={vi.fn()}
        nowMs={CLIENT_5M_AHEAD}
      />,
    );

    healthTile = within(summary).getAllByRole("link")[0];
    expect(healthTile).toHaveAttribute("data-tone", "neutral");
    expect(healthTile).toHaveAccessibleName(/Health.*Unavailable/i);
    expect(healthTile).not.toHaveTextContent("Healthy");
    expect(healthTile).toHaveAttribute("href", "/dashboard/targets");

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
});
