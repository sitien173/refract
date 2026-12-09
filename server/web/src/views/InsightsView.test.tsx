import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { StatsResponse, TokenTotals } from "../api";
import { InsightsView } from "./InsightsView";

const totals = (values: Partial<TokenTotals> = {}): TokenTotals => ({
  input: 0,
  uncached_input: 0,
  output: 0,
  cache_read: 0,
  cache_write: 0,
  jobs: 0,
  cache_hit_ratio: 0,
  ...values,
});

const empty: StatsResponse = {
  days: 7,
  work_delegated: { by_agent: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
  failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
  tokens: { total: totals(), by_backend: {}, by_model: {}, by_target: {} },
};

const gpt = totals({ input: 1000, uncached_input: 600, output: 200, cache_read: 400, jobs: 1, cache_hit_ratio: 0.4 });
const claude = totals({ input: 1300, uncached_input: 1030, output: 400, cache_read: 150, cache_write: 120, jobs: 2, cache_hit_ratio: 0.1271186440677966 });
const none = totals({ jobs: 1 });
const combinedTotal = totals({
  input: 2300,
  uncached_input: 1630,
  output: 600,
  cache_read: 550,
  cache_write: 120,
  jobs: 4,
  cache_hit_ratio: 550 / (1630 + 550),
});

const full: StatsResponse = {
  days: 7,
  work_delegated: {
    by_agent: { consult: { succeeded: 1, failed: 1 }, implement: { failed: 1, succeeded: 1 } },
    by_state: { succeeded: 2, failed: 2 },
    breakdown: [
      { profile: "default", agent: "consult", target: "t1", state: "succeeded", jobs: 1 },
      { profile: "default", agent: "consult", target: "t1", state: "failed", jobs: 1 },
      { profile: "default", agent: "implement", target: "t2", state: "failed", jobs: 1 },
      { profile: "default", agent: "implement", target: "t2", state: "succeeded", jobs: 1 },
    ],
    worker_hours: 0.075,
    success_rate: 0.5,
    daily: { "2026-11-09": { succeeded: 1, failed: 1 }, "2026-11-10": { succeeded: 3, failed: 0 } },
  },
  failover_saves: {
    skipped_targets: 4,
    retries: 2,
    attempts_by_reason: { initial: 9, retry: 2, fresh_session: 1, fallback: 4, resume: 3 },
    unknown_skipped_targets: 1,
    unknown_attempts: 3,
  },
  tokens: {
    total: combinedTotal,
    by_backend: { codex: gpt, claude, unassigned: none },
    by_model: { "gpt-x": gpt, "claude-y": claude, unassigned: none },
    by_target: { t1: gpt, t2: claude, unassigned: none },
  },
};

const renderView = (props: Partial<Parameters<typeof InsightsView>[0]> = {}) => {
  const onDaysChange = vi.fn();
  const onNavigate = vi.fn();
  render(<InsightsView stats={full} days={7} loading={false} error={null} onDaysChange={onDaysChange} onNavigate={onNavigate} {...props} />);
  return { onDaysChange, onNavigate };
};

const kpi = (name: string) => screen.getByText(name, { selector: "dt" }).nextElementSibling;

it("shows empty-state texts instead of 0.0% when no jobs finished and no token data exists", () => {
  renderView({ stats: empty });
  expect(screen.getByRole("heading", { name: "Insights" })).toBeInTheDocument();
  expect(screen.queryByRole("navigation", { name: "Views" })).not.toBeInTheDocument();
  expect(kpi("Jobs finished")).toHaveTextContent("0");
  expect(kpi("Success rate")).toHaveTextContent("No finished jobs");
  expect(kpi("Worker hours")).toHaveTextContent("0.00");
  expect(kpi("Cache hit ratio")).toHaveTextContent("No token data");
  expect(kpi("Failover saves")).toHaveTextContent("0");
  expect(screen.getByRole("group", { name: /Daily jobs finished/ })).toBeInTheDocument();
  expect(screen.getByText("No token usage in this window.")).toBeInTheDocument();
  expect(screen.queryByRole("heading", { name: "Estimated cost" })).not.toBeInTheDocument();
  expect(screen.queryByRole("table", { name: "Jobs by profile, agent, target, and state" })).not.toBeInTheDocument();
});

it("shows No finished jobs when only cancelled jobs finished and No token data when only output tokens exist", () => {
  const cancelledOnly: StatsResponse = {
    ...empty,
    work_delegated: {
      ...empty.work_delegated,
      by_agent: { consult: { cancelled: 3 } },
      by_state: { cancelled: 3 },
      breakdown: [{ profile: "default", agent: "consult", target: "t1", state: "cancelled", jobs: 3 }],
    },
    tokens: {
      total: totals({ output: 50, jobs: 3 }),
      by_backend: { unassigned: totals({ output: 50, jobs: 3 }) },
      by_model: { unassigned: totals({ output: 50, jobs: 3 }) },
      by_target: { unassigned: totals({ output: 50, jobs: 3 }) },
    },
  };
  renderView({ stats: cancelledOnly });
  expect(kpi("Jobs finished")).toHaveTextContent("3");
  expect(kpi("Success rate")).toHaveTextContent("No finished jobs");
  expect(kpi("Cache hit ratio")).toHaveTextContent("No token data");
  expect(within(screen.getByRole("table", { name: "Jobs by profile, agent, target, and state" })).getByText("cancelled")).toBeInTheDocument();
});

it("shows 0.0% cache hit ratio when input tokens exist with zero cache reads", () => {
  const zeroCacheHit = totals({ input: 500, uncached_input: 500, output: 100, cache_read: 0, jobs: 1, cache_hit_ratio: 0 });
  renderView({
    stats: {
      ...full,
      tokens: { total: zeroCacheHit, by_backend: { codex: zeroCacheHit }, by_model: { "gpt-x": zeroCacheHit }, by_target: { t1: zeroCacheHit } },
    },
  });
  expect(kpi("Cache hit ratio")).toHaveTextContent("0.0%");
});

it("shows the cache hit ratio instead of No token data when input tokens are positive with zero uncached_input and cache_read", () => {
  const inputOnly = totals({ input: 500, uncached_input: 0, output: 100, cache_read: 0, jobs: 1, cache_hit_ratio: 0 });
  renderView({
    stats: {
      ...full,
      tokens: { total: inputOnly, by_backend: { codex: inputOnly }, by_model: { "gpt-x": inputOnly }, by_target: { t1: inputOnly } },
    },
  });
  expect(kpi("Cache hit ratio")).toHaveTextContent("0.0%");
  expect(kpi("Cache hit ratio")).not.toHaveTextContent("No token data");
});

it("shows loading and error states without stats, and keeps existing data visible during refresh errors or background refetches", () => {
  const { unmount } = render(<InsightsView stats={null} days={7} loading error={null} onDaysChange={vi.fn()} onNavigate={vi.fn()} />);
  expect(screen.getByRole("status")).toHaveTextContent("Loading insights");
  unmount();

  const second = render(<InsightsView stats={null} days={7} loading={false} error="daemon offline" onDaysChange={vi.fn()} onNavigate={vi.fn()} />);
  expect(screen.getByRole("alert")).toHaveTextContent("daemon offline");
  second.unmount();

  const third = render(<InsightsView stats={full} days={7} loading={false} error="timed out" onDaysChange={vi.fn()} onNavigate={vi.fn()} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Refresh failed: timed out");
  expect(kpi("Success rate")).toHaveTextContent("50.0%");
  third.unmount();

  renderView({ stats: full, loading: true });
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
  expect(kpi("Success rate")).toHaveTextContent("50.0%");
});

it("shows work delegated KPIs, daily chart with local timezone offset, and breakdown table", () => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-11-10T02:00:00Z"));
  const tzSpy = vi.spyOn(Date.prototype, "getTimezoneOffset").mockReturnValue(480); // UTC-8 -> -480 minutes
  try {
    renderView({ stats: { ...full, days: 1 }, days: 1 });
    expect(kpi("Jobs finished")).toHaveTextContent("4");
    expect(kpi("Succeeded")).toHaveTextContent("2");
    expect(kpi("Failed")).toHaveTextContent("2");
    expect(kpi("Success rate")).toHaveTextContent("50.0%");
    expect(kpi("Worker hours")).toHaveTextContent("0.07");
    expect(kpi("Cache hit ratio")).toHaveTextContent("25.2%");
    expect(screen.getByRole("group", { name: /Daily jobs finished/ })).toBeInTheDocument();

    const table = screen.getByRole("table", { name: "Daily jobs finished" });
    // Local time at 2026-11-10T02:00:00Z in UTC-8 is 2026-11-09 18:00, so 1-day range includes 2026-11-08 and 2026-11-09 (+ unioned 2026-11-10).
    expect(within(table).getByText("2026-11-08")).toBeInTheDocument();
    expect(within(table).getByText("2026-11-09")).toBeInTheDocument();
    expect(within(table).getByText("2026-11-10")).toBeInTheDocument();
  } finally {
    tzSpy.mockRestore();
    vi.useRealTimers();
  }
});

it("shows failover saves with a note for unknown counts and hides it when zero", () => {
  const { unmount } = render(<InsightsView stats={full} days={7} loading={false} error={null} onDaysChange={vi.fn()} onNavigate={vi.fn()} />);
  expect(kpi("Failover saves")).toHaveTextContent("6");
  expect(kpi("Jobs saved by skipping a target")).toHaveTextContent("4");
  expect(kpi("Jobs saved by a same-target retry")).toHaveTextContent("2");
  expect(kpi("Initial attempts")).toHaveTextContent("9");
  expect(kpi("Retry attempts")).toHaveTextContent("2");
  expect(kpi("Fresh session attempts")).toHaveTextContent("1");
  expect(kpi("Fallback attempts")).toHaveTextContent("4");
  expect(kpi("Resume attempts")).toHaveTextContent("3");
  expect(screen.getByText("Unknown for 1 job (skipped targets) and 3 jobs (attempts).")).toBeInTheDocument();
  unmount();

  renderView({ stats: { ...full, failover_saves: { ...full.failover_saves, unknown_skipped_targets: 0, unknown_attempts: 0 } } });
  expect(screen.queryByText(/Unknown for/)).not.toBeInTheDocument();
});

it("shows token KPI totals and tables per model, backend, and target with cache ratio bars and thousands separators", () => {
  const big = totals({ input: 1_500_000, uncached_input: 1_234_567, output: 2_000_000, cache_read: 265_433, cache_write: 12_345, jobs: 1234, cache_hit_ratio: 0.18 });
  renderView({ stats: { ...full, tokens: { total: big, by_backend: { claude: big }, by_model: { "claude-y": big }, by_target: { t2: big } } } });

  expect(kpi("Cache hit ratio")).toHaveTextContent("18.0%");
  expect(kpi("Uncached input")).toHaveTextContent("1,234,567");
  expect(kpi("Output")).toHaveTextContent("2,000,000");
  expect(kpi("Cache read")).toHaveTextContent("265,433");

  const table = screen.getByRole("table", { name: "Tokens by model" });
  const row = within(table).getAllByRole("row")[1];
  expect(
    within(row)
      .getAllByRole("cell")
      .map((cell) => cell.textContent),
  ).toEqual(["claude-y", "1,234", "1,234,567", "2,000,000", "265,433", "12,345", "18.0%"]);
  expect(within(row).getByRole("meter", { name: "Cache hit ratio for claude-y" })).toHaveAttribute("aria-valuenow", "18");
  expect(screen.getByRole("table", { name: "Tokens by backend" })).toBeInTheDocument();
  expect(screen.getByRole("table", { name: "Tokens by target" })).toBeInTheDocument();
});

it("marks the current window, reports window changes, and navigates back to console jobs", () => {
  const { onDaysChange, onNavigate } = renderView({ days: 30 });
  expect(screen.getByRole("button", { name: "30 days" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(screen.getByRole("button", { name: "365 days" }));
  expect(onDaysChange).toHaveBeenCalledWith(365);
  expect(screen.getByRole("button", { name: "1 day" })).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Back to console" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs");
});

it("uses Python tie-to-even rounding for worker hours, success rate, and cache hit ratio", () => {
  renderView({
    stats: {
      ...full,
      work_delegated: { ...full.work_delegated, worker_hours: 0.125, success_rate: 0.0625 },
      tokens: { ...full.tokens, total: totals({ input: 1600, uncached_input: 1500, cache_read: 100, jobs: 1, cache_hit_ratio: 0.0625 }) },
    },
  });
  expect(kpi("Worker hours")).toHaveTextContent(/^0\.12$/);
  expect(kpi("Success rate")).toHaveTextContent(/^6\.2%$/);
  expect(kpi("Cache hit ratio")).toHaveTextContent(/^6\.2%$/);
});
