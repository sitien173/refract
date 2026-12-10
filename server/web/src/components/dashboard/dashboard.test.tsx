import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { StatsSeriesBucket } from "../../api";
import { fixed } from "../../lib/format";
import { buildChartSeries, extractCacheHitRatios } from "../../lib/series";
import { DashboardRow, dashboardRowStorageKey } from "./DashboardRow";
import { LegendTable } from "./LegendTable";
import { Panel } from "./Panel";
import { StatPanel } from "./StatPanel";
import { TimeRangePicker } from "./TimeRangePicker";
import { TimeSeriesPanel } from "./TimeSeriesPanel";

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

const T0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;

function sampleCountSeries() {
  return buildChartSeries({
    buckets: [
      makeBucket(T0, { jobs_finished_by_state: { succeeded: 4, failed: 1 } }),
      makeBucket(T0 + 3600, { jobs_finished_by_state: { succeeded: 2 } }),
      makeBucket(T0 + 7200, { jobs_finished_by_state: { succeeded: 6, failed: 2 } }),
    ],
    bucketS: 3600,
    extract: (b) => b.jobs_finished_by_state,
    missing: "zero",
    tzOffsetMinutes: 0,
    order: ["succeeded", "failed"],
    labelMap: { succeeded: "Succeeded", failed: "Failed" },
    colors: { succeeded: "var(--color-success)", failed: "var(--color-destructive)" },
  });
}

function sampleRatioSeries() {
  return buildChartSeries({
    buckets: [
      makeBucket(T0, {
        tokens_by_model: {
          "claude-sonnet": { total: 2000, cache_hit_ratio: 0.25 },
          "empty-model": { total: 100, cache_hit_ratio: null },
        },
      }),
      makeBucket(T0 + 86400, {
        tokens_by_model: {
          "claude-sonnet": { total: 1500, cache_hit_ratio: 0.75 },
          "empty-model": { total: 50, cache_hit_ratio: null },
        },
      }),
    ],
    bucketS: 86400,
    extract: extractCacheHitRatios,
    missing: "gap",
    tzOffsetMinutes: 0,
  });
}

describe("Panel", () => {
  it("renders title, description, range label, action, and preserves children with Refresh failed on error", () => {
    render(
      <Panel
        title="Jobs finished"
        description="Counts per bucket"
        rangeLabel="Showing 7 days"
        action={<button type="button">Refresh</button>}
        error="Gateway timeout"
        hasData={true}
      >
        <p>Existing content</p>
      </Panel>,
    );

    const region = screen.getByRole("region", { name: "Jobs finished" });
    expect(within(region).getByText("Counts per bucket")).toBeInTheDocument();
    expect(within(region).getByText("Showing 7 days")).toBeInTheDocument();
    expect(within(region).getByRole("button", { name: "Refresh" })).toBeInTheDocument();
    expect(within(region).getByRole("alert")).toHaveTextContent("Refresh failed: Gateway timeout");
    expect(within(region).getByText("Existing content")).toBeInTheDocument();
  });

  it("shows plain error text without children when no data exists and loading text when loading", () => {
    const { rerender } = render(
      <Panel title="Tokens" error="Network error" hasData={false}>
        <p>Hidden child</p>
      </Panel>,
    );
    expect(screen.getByRole("alert")).toHaveTextContent("Network error");
    expect(screen.getByRole("alert")).not.toHaveTextContent("Refresh failed");
    expect(screen.queryByText("Hidden child")).not.toBeInTheDocument();

    rerender(
      <Panel title="Tokens" loading={true} hasData={false} loadingText="Loading tokens…">
        <p>Hidden child</p>
      </Panel>,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Loading tokens…");
    expect(screen.queryByText("Hidden child")).not.toBeInTheDocument();
  });
});

describe("StatPanel", () => {
  it("renders value, unit, detail, badge, range label, Refresh failed, and link navigation", () => {
    const onNavigate = vi.fn();
    render(
      <StatPanel
        title="Success rate"
        value="92.5"
        unit="%"
        badge="Healthy"
        detail="37 of 40 jobs"
        rangeLabel="7 days"
        tone="success"
        href="/dashboard/jobs?state=succeeded"
        onNavigate={onNavigate}
        error="Temporary failure"
        hasData={true}
      />,
    );

    const link = screen.getByRole("link", { name: /Success rate/ });
    expect(link).toHaveAttribute("href", "/dashboard/jobs?state=succeeded");
    expect(link).toHaveTextContent("92.5");
    expect(link).toHaveTextContent("%");
    expect(link).toHaveTextContent("Healthy");
    expect(link).toHaveTextContent("37 of 40 jobs");
    expect(link).toHaveTextContent("7 days");
    expect(within(link).getByRole("alert")).toHaveTextContent("Refresh failed: Temporary failure");

    fireEvent.click(link);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=succeeded");
  });

  it("renders a named region without link when href is omitted and shows plain error when hasData is false", () => {
    render(<StatPanel title="Worker hours" value="12.5" error="Stats unavailable" hasData={false} />);
    const region = screen.getByRole("region", { name: "Worker hours" });
    expect(within(region).getByRole("alert")).toHaveTextContent("Stats unavailable");
    expect(within(region).getByRole("alert")).not.toHaveTextContent("Refresh failed");
    expect(within(region).queryByText("12.5")).not.toBeInTheDocument();
  });
});

describe("LegendTable", () => {
  it("renders Min, Max, Mean, Median, and Count values and shows dashes for an empty series", () => {
    const data = sampleRatioSeries();
    render(<LegendTable ariaLabel="Cache hit ratio legend" series={data.series} formatValue={(v) => `${fixed(v * 100, 1)}%`} />);

    const table = screen.getByRole("table", { name: "Cache hit ratio legend" });
    const headers = within(table)
      .getAllByRole("columnheader")
      .map((cell) => cell.textContent);
    expect(headers).toEqual(["Series", "Min", "Max", "Mean", "Median", "Count"]);

    const rows = within(table).getAllByRole("row");
    expect(rows).toHaveLength(3);

    const claudeCells = within(rows[1])
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(claudeCells).toEqual(["claude-sonnet", "25.0%", "75.0%", "50.0%", "50.0%", "2"]);

    const emptyCells = within(rows[2])
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(emptyCells).toEqual(["empty-model", "-", "-", "-", "-", "-"]);
  });

  it("uses item.tooltip as the title when provided and falls back to item.label", () => {
    render(
      <LegendTable
        ariaLabel="Project legend"
        series={[
          { key: "s0", label: "refract", tooltip: "/work/refract", color: "#111111", stats: { min: 1, max: 1, mean: 1, median: 1, count: 1 } },
          { key: "s1", label: "Removed worktrees", color: "#222222", stats: { min: 2, max: 2, mean: 2, median: 2, count: 1 } },
        ]}
      />,
    );
    expect(screen.getByText("refract")).toHaveAttribute("title", "/work/refract");
    expect(screen.getByText("Removed worktrees")).toHaveAttribute("title", "Removed worktrees");
  });
});

describe("TimeSeriesPanel", () => {
  it("renders legend values, named screen-reader data table, and range label", () => {
    const data = sampleCountSeries();
    render(<TimeSeriesPanel title="Jobs finished by state" variant="stacked-bar" data={data} rangeLabel="Last 1 day" initialDimension={{ width: 600, height: 200 }} />);

    const panel = screen.getByRole("region", { name: "Jobs finished by state" });
    expect(within(panel).getByText("Last 1 day")).toBeInTheDocument();

    const legend = within(panel).getByRole("table", { name: "Jobs finished by state legend" });
    const legendRows = within(legend).getAllByRole("row");
    expect(legendRows).toHaveLength(3);
    expect(
      within(legendRows[1])
        .getAllByRole("cell")
        .map((c) => c.textContent),
    ).toEqual(["Succeeded", "2", "6", "4", "4", "3"]);
    expect(
      within(legendRows[2])
        .getAllByRole("cell")
        .map((c) => c.textContent),
    ).toEqual(["Failed", "0", "2", "1", "1", "3"]);

    const srTable = within(panel).getByRole("table", { name: "Jobs finished by state data" });
    expect(srTable).toHaveClass("sr-only");
    const srRows = within(srTable).getAllByRole("row");
    expect(srRows).toHaveLength(4);
    expect(
      within(srRows[0])
        .getAllByRole("columnheader")
        .map((c) => c.textContent),
    ).toEqual(["Time", "Succeeded", "Failed"]);
    expect(
      within(srRows[1])
        .getAllByRole("cell")
        .map((c) => c.textContent),
    ).toEqual(["2026-11-10 00:00", "4", "1"]);
    expect(
      within(srRows[2])
        .getAllByRole("cell")
        .map((c) => c.textContent),
    ).toEqual(["2026-11-10 01:00", "2", "0"]);
  });

  it("renders dashes for gap values in the screen-reader table and legend row of an empty series", () => {
    const data = sampleRatioSeries();
    render(<TimeSeriesPanel title="Cache hit ratio" variant="line" data={data} formatValue={(v) => `${fixed(v * 100, 1)}%`} initialDimension={{ width: 600, height: 200 }} />);

    const legend = screen.getByRole("table", { name: "Cache hit ratio legend" });
    const legendRows = within(legend).getAllByRole("row");
    expect(
      within(legendRows[2])
        .getAllByRole("cell")
        .map((c) => c.textContent),
    ).toEqual(["empty-model", "-", "-", "-", "-", "-"]);

    const srTable = screen.getByRole("table", { name: "Cache hit ratio data" });
    const srRows = within(srTable).getAllByRole("row");
    expect(
      within(srRows[1])
        .getAllByRole("cell")
        .map((c) => c.textContent),
    ).toEqual(["2026-11-10", "25.0%", "-"]);
  });

  it("shows Refresh failed while keeping existing chart data and plain error when no data exists", () => {
    const data = sampleCountSeries();
    const { rerender } = render(
      <TimeSeriesPanel title="Jobs finished by state" variant="stacked-bar" data={data} error="Upstream 503" initialDimension={{ width: 600, height: 200 }} />,
    );

    expect(screen.getByRole("alert")).toHaveTextContent("Refresh failed: Upstream 503");
    expect(screen.getByRole("table", { name: "Jobs finished by state legend" })).toBeInTheDocument();
    expect(screen.getByRole("table", { name: "Jobs finished by state data" })).toBeInTheDocument();

    rerender(<TimeSeriesPanel title="Jobs finished by state" variant="stacked-bar" data={null} error="Upstream 503" />);
    expect(screen.getByRole("alert")).toHaveTextContent("Upstream 503");
    expect(screen.getByRole("alert")).not.toHaveTextContent("Refresh failed");
    expect(screen.queryByRole("table", { name: "Jobs finished by state legend" })).not.toBeInTheDocument();
  });

  it("shows No data in this window when series has no values", () => {
    const empty = buildChartSeries({
      buckets: [makeBucket(T0), makeBucket(T0 + 3600)],
      bucketS: 3600,
      extract: (b) => b.jobs_finished_by_state,
      missing: "zero",
      tzOffsetMinutes: 0,
    });
    render(<TimeSeriesPanel title="Jobs finished by state" variant="stacked-bar" data={empty} rangeLabel="Last 7 days" />);

    expect(screen.getByText("No data in this window")).toBeInTheDocument();
    expect(screen.getByText("Last 7 days")).toBeInTheDocument();
    expect(screen.queryByRole("table", { name: "Jobs finished by state legend" })).not.toBeInTheDocument();
  });

  it("supports keyboard focus and arrow, Home, and End navigation across chart points", () => {
    const data = sampleCountSeries();
    render(<TimeSeriesPanel title="Jobs finished by state" variant="line" data={data} initialDimension={{ width: 600, height: 200 }} />);

    const pointsGroup = screen.getByRole("group", { name: "Jobs finished by state data points" });
    const points = within(pointsGroup).getAllByRole("button");
    expect(points).toHaveLength(3);
    expect(points.filter((el) => el.getAttribute("tabindex") === "0")).toHaveLength(1);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    fireEvent.focus(points[0]);
    expect(screen.getByRole("tooltip")).toHaveTextContent("2026-11-10 00:00");
    expect(screen.getByRole("tooltip")).toHaveTextContent("Succeeded: 4");

    fireEvent.keyDown(points[0], { key: "ArrowRight" });
    expect(points[1]).toHaveFocus();
    expect(screen.getByRole("tooltip")).toHaveTextContent("2026-11-10 01:00");
    expect(screen.getByRole("tooltip")).toHaveTextContent("Succeeded: 2");

    fireEvent.keyDown(points[1], { key: "End" });
    expect(points[2]).toHaveFocus();
    expect(screen.getByRole("tooltip")).toHaveTextContent("2026-11-10 02:00");

    // Clamps at end
    fireEvent.keyDown(points[2], { key: "ArrowRight" });
    expect(points[2]).toHaveFocus();

    fireEvent.keyDown(points[2], { key: "ArrowLeft" });
    expect(points[1]).toHaveFocus();

    fireEvent.keyDown(points[1], { key: "Home" });
    expect(points[0]).toHaveFocus();

    // Clamps at start
    fireEvent.keyDown(points[0], { key: "ArrowLeft" });
    expect(points[0]).toHaveFocus();

    fireEvent.blur(points[0]);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("shows series tooltip in keyboard point tooltip and legend title when provided", () => {
    const data = buildChartSeries({
      buckets: [makeBucket(T0, { mean_attempt_duration_ms_by_project: { "/work/alpha": 4200, "Removed worktrees": 1000 } })],
      bucketS: 86400,
      extract: (b) => b.mean_attempt_duration_ms_by_project,
      missing: "gap",
      tzOffsetMinutes: 0,
      labelMap: { "/work/alpha": "alpha", "Removed worktrees": "Removed worktrees" },
      tooltipMap: { "/work/alpha": "/work/alpha" },
    });
    render(<TimeSeriesPanel title="Mean attempt duration by project" variant="line" data={data} initialDimension={{ width: 600, height: 200 }} />);

    const legend = screen.getByRole("table", { name: "Mean attempt duration by project legend" });
    expect(within(legend).getByText("alpha")).toHaveAttribute("title", "/work/alpha");
    expect(within(legend).getByText("Removed worktrees")).toHaveAttribute("title", "Removed worktrees");

    const point = within(screen.getByRole("group", { name: "Mean attempt duration by project data points" })).getAllByRole("button")[0];
    fireEvent.focus(point);
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip).toHaveTextContent("/work/alpha: 4,200");
    expect(tooltip).toHaveTextContent("Removed worktrees: 1,000");
  });

  it("smoke-renders Recharts with a fixed initialDimension and keeps hostile labels out of CSS", () => {
    const hostileLabel = "evil}; body { display: none } /*";
    const data = buildChartSeries({
      buckets: [
        makeBucket(T0, { tokens_by_model: { [hostileLabel]: { total: 500, cache_hit_ratio: 0.5 } } }),
        makeBucket(T0 + 3600, { tokens_by_model: { [hostileLabel]: { total: 900, cache_hit_ratio: 0.8 } } }),
      ],
      bucketS: 3600,
      extract: (b) => ({ [hostileLabel]: b.tokens_by_model[hostileLabel]?.total }),
      missing: "zero",
      tzOffsetMinutes: 0,
    });

    for (const variant of ["line", "stacked-area", "stacked-bar"] as const) {
      const { container, unmount } = render(<TimeSeriesPanel title="Tokens by model" variant={variant} data={data} initialDimension={{ width: 640, height: 220 }} />);

      const chartSlot = container.querySelector('[data-slot="chart"]');
      expect(chartSlot).toBeInTheDocument();
      expect(container.querySelector(".recharts-responsive-container")).toBeInTheDocument();
      const styleTag = chartSlot?.querySelector("style");
      expect(styleTag?.textContent).toContain("--color-s0:");
      expect(styleTag?.textContent).not.toContain("evil");
      expect(screen.getByRole("table", { name: "Tokens by model legend" })).toHaveTextContent(hostileLabel);
      unmount();
    }
  });
});

describe("DashboardRow", () => {
  it("toggles open state via collapsible and persists it in localStorage across remounts", () => {
    const key = dashboardRowStorageKey("jobs");
    const first = render(
      <DashboardRow id="jobs" title="Jobs" summary="4 panels">
        <p>Jobs row body</p>
      </DashboardRow>,
    );

    const trigger = screen.getByRole("button", { name: /Jobs/ });
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Jobs row body")).toBeVisible();

    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Jobs row body")).not.toBeInTheDocument();
    expect(window.localStorage.getItem(key)).toBe("closed");
    first.unmount();

    render(
      <DashboardRow id="jobs" title="Jobs" summary="4 panels">
        <p>Jobs row body</p>
      </DashboardRow>,
    );
    const remountTrigger = screen.getByRole("button", { name: /Jobs/ });
    expect(remountTrigger).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Jobs row body")).not.toBeInTheDocument();

    fireEvent.click(remountTrigger);
    expect(remountTrigger).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Jobs row body")).toBeVisible();
    expect(window.localStorage.getItem(key)).toBe("open");
  });

  it("falls back to in-memory state when localStorage throws on read and write", () => {
    const originalDescriptor = Object.getOwnPropertyDescriptor(window, "localStorage");
    Object.defineProperty(window, "localStorage", {
      configurable: true,
      get() {
        throw new DOMException("Storage disabled", "SecurityError");
      },
    });
    try {
      render(
        <DashboardRow id="tokens" title="Tokens">
          <p>Tokens row body</p>
        </DashboardRow>,
      );

      const trigger = screen.getByRole("button", { name: "Tokens" });
      expect(trigger).toHaveAttribute("aria-expanded", "true");
      expect(screen.getByText("Tokens row body")).toBeVisible();

      fireEvent.click(trigger);
      expect(trigger).toHaveAttribute("aria-expanded", "false");
      expect(screen.queryByText("Tokens row body")).not.toBeInTheDocument();

      fireEvent.click(trigger);
      expect(trigger).toHaveAttribute("aria-expanded", "true");
      expect(screen.getByText("Tokens row body")).toBeVisible();
    } finally {
      if (originalDescriptor) {
        Object.defineProperty(window, "localStorage", originalDescriptor);
      }
    }
  });

  it("survives localStorage.getItem and setItem throwing QuotaExceededError", () => {
    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new DOMException("Read denied", "SecurityError");
    });
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    });
    try {
      render(
        <DashboardRow id="failover" title="Failover">
          <p>Failover row body</p>
        </DashboardRow>,
      );
      const trigger = screen.getByRole("button", { name: "Failover" });
      expect(trigger).toHaveAttribute("aria-expanded", "true");
      fireEvent.click(trigger);
      expect(trigger).toHaveAttribute("aria-expanded", "false");
      expect(screen.queryByText("Failover row body")).not.toBeInTheDocument();
    } finally {
      getSpy.mockRestore();
      setSpy.mockRestore();
    }
  });
});

describe("TimeRangePicker", () => {
  it("offers 1, 7, 30, and 365 days, marks the active option, and reports selection changes", () => {
    const onChange = vi.fn();
    render(<TimeRangePicker value={7} onChange={onChange} />);

    const group = screen.getByRole("group", { name: "Time range" });
    const buttons = within(group).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual(["1 day", "7 days", "30 days", "365 days"]);
    expect(within(group).getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "true");
    expect(within(group).getByRole("button", { name: "30 days" })).toHaveAttribute("aria-pressed", "false");

    fireEvent.click(within(group).getByRole("button", { name: "30 days" }));
    fireEvent.click(within(group).getByRole("button", { name: "1 day" }));
    fireEvent.click(within(group).getByRole("button", { name: "365 days" }));
    expect(onChange.mock.calls).toEqual([[30], [1], [365]]);
  });
});
