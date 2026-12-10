import { describe, expect, it } from "vitest";
import type { StatsSeriesBucket } from "../api";
import { buildChartSeries, computeSeriesStats, extractCacheHitRatios, extractTokenTotals, formatBucketFullLabel, formatBucketLabel } from "./series";

function bucket(startS: number, overrides: Partial<StatsSeriesBucket> = {}): StatsSeriesBucket {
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

describe("computeSeriesStats", () => {
  it("computes min, max, mean, median, and count for odd counts", () => {
    expect(computeSeriesStats([30, 10, 20])).toEqual({
      min: 10,
      max: 30,
      mean: 20,
      median: 20,
      count: 3,
    });
  });

  it("computes median as the average of the two middle values for even counts", () => {
    expect(computeSeriesStats([40, 10, 20, 30])).toEqual({
      min: 10,
      max: 40,
      mean: 25,
      median: 25,
      count: 4,
    });
  });

  it("counts zeros and excludes null, undefined, and non-finite gaps", () => {
    expect(computeSeriesStats([0, null, 6, undefined, 0, Number.NaN])).toEqual({
      min: 0,
      max: 6,
      mean: 2,
      median: 0,
      count: 3,
    });
    expect(computeSeriesStats([0])).toEqual({
      min: 0,
      max: 0,
      mean: 0,
      median: 0,
      count: 1,
    });
  });

  it("returns nulls and count 0 for a series with no values", () => {
    expect(computeSeriesStats([])).toEqual({
      min: null,
      max: null,
      mean: null,
      median: null,
      count: 0,
    });
    expect(computeSeriesStats([null, undefined, null])).toEqual({
      min: null,
      max: null,
      mean: null,
      median: null,
      count: 0,
    });
  });
});

describe("bucket timestamp formatting", () => {
  it("formats sub-day and daily buckets deterministically with UTC and non-whole-hour offsets", () => {
    // 2026-11-10T00:00:00Z
    const utcMidnight = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    expect(formatBucketLabel(utcMidnight, 3600, 0)).toBe("Nov 10 00:00");
    expect(formatBucketFullLabel(utcMidnight, 3600, 0)).toBe("2026-11-10 00:00");

    // +345 minutes = +05:45
    expect(formatBucketLabel(utcMidnight, 3600, 345)).toBe("Nov 10 05:45");
    expect(formatBucketFullLabel(utcMidnight, 21600, 345)).toBe("2026-11-10 05:45");

    // -210 minutes = -03:30 -> 2026-11-09 20:30
    expect(formatBucketFullLabel(utcMidnight, 3600, -210)).toBe("2026-11-09 20:30");

    // Daily bucket
    expect(formatBucketLabel(utcMidnight, 86400, 0)).toBe("Nov 10");
    expect(formatBucketFullLabel(utcMidnight, 86400, 0)).toBe("2026-11-10");
  });
});

describe("buildChartSeries", () => {
  it("fills missing counts with zeros and counts those zeros in legend stats", () => {
    const t0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    const buckets = [
      bucket(t0, { jobs_finished_by_state: { succeeded: 4, failed: 1 } }),
      bucket(t0 + 3600, { jobs_finished_by_state: { succeeded: 2 } }),
      bucket(t0 + 7200, { jobs_finished_by_state: {} }),
    ];

    const result = buildChartSeries({
      buckets,
      bucketS: 3600,
      extract: (b) => b.jobs_finished_by_state,
      missing: "zero",
      tzOffsetMinutes: 0,
      order: ["succeeded", "failed"],
      labelMap: { succeeded: "Succeeded", failed: "Failed" },
      colors: { succeeded: "var(--color-success)", failed: "var(--color-destructive)" },
    });

    expect(result.hasData).toBe(true);
    expect(result.series).toEqual([
      {
        key: "s0",
        label: "Succeeded",
        color: "var(--color-success)",
        stats: { min: 0, max: 4, mean: 2, median: 2, count: 3 },
      },
      {
        key: "s1",
        label: "Failed",
        color: "var(--color-destructive)",
        stats: { min: 0, max: 1, mean: 1 / 3, median: 0, count: 3 },
      },
    ]);
    expect(result.rows).toEqual([
      { start_s: t0, label: "Nov 10 00:00", fullLabel: "2026-11-10 00:00", s0: 4, s1: 1 },
      { start_s: t0 + 3600, label: "Nov 10 01:00", fullLabel: "2026-11-10 01:00", s0: 2, s1: 0 },
      { start_s: t0 + 7200, label: "Nov 10 02:00", fullLabel: "2026-11-10 02:00", s0: 0, s1: 0 },
    ]);
  });

  it("leaves missing rates and durations as gaps without counting gaps in stats", () => {
    const t0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    const buckets = [
      bucket(t0, { success_rate_by_target: { primary: 1.0 } }),
      bucket(t0 + 21600, { success_rate_by_target: { backup: 0.0 } }),
      bucket(t0 + 43200, { success_rate_by_target: { primary: 0.5, backup: 0.5 } }),
      bucket(t0 + 64800, { success_rate_by_target: {} }),
    ];

    const result = buildChartSeries({
      buckets,
      bucketS: 21600,
      extract: (b) => b.success_rate_by_target,
      missing: "gap",
      tzOffsetMinutes: 0,
    });

    expect(result.hasData).toBe(true);
    expect(result.series.map((s) => ({ key: s.key, label: s.label, stats: s.stats }))).toEqual([
      { key: "s0", label: "backup", stats: { min: 0, max: 0.5, mean: 0.25, median: 0.25, count: 2 } },
      { key: "s1", label: "primary", stats: { min: 0.5, max: 1, mean: 0.75, median: 0.75, count: 2 } },
    ]);
    expect(result.rows.map((r) => [r.s0, r.s1])).toEqual([
      [null, 1],
      [0, null],
      [0.5, 0.5],
      [null, null],
    ]);
  });

  it("assigns safe internal keys and keeps hostile API labels out of row and series keys", () => {
    const t0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    const hostileA = "evil}; body { display: none } /*";
    const hostileB = "openai/gpt-4.1:mini";
    const hostileC = "constructor";
    const map: Record<string, number> = Object.create(null);
    map[hostileA] = 100;
    map[hostileB] = 200;
    map[hostileC] = 300;
    Object.defineProperty(map, "__proto__", { value: 400, enumerable: true });

    const result = buildChartSeries({
      buckets: [bucket(t0, { mean_attempt_duration_ms_by_project: map })],
      bucketS: 3600,
      extract: (b) => b.mean_attempt_duration_ms_by_project,
      missing: "gap",
      tzOffsetMinutes: 0,
    });

    expect(result.hasData).toBe(true);
    expect(result.series.every((item) => /^s\d+$/.test(item.key))).toBe(true);
    expect(result.series.map((item) => item.label).sort()).toEqual(["__proto__", hostileC, hostileA, hostileB].sort());
    const rowKeys = Object.keys(result.rows[0]);
    for (const bad of ["__proto__", hostileA, hostileB, hostileC]) {
      expect(rowKeys).not.toContain(bad);
    }
  });

  it("reports hasData false when all buckets are empty or all series values are null", () => {
    const t0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    expect(
      buildChartSeries({
        buckets: [],
        bucketS: 3600,
        extract: (b) => b.jobs_finished_by_state,
        missing: "zero",
      }),
    ).toEqual({ rows: [], series: [], hasData: false });

    const emptyBuckets = [bucket(t0), bucket(t0 + 3600)];
    const emptyCounts = buildChartSeries({
      buckets: emptyBuckets,
      bucketS: 3600,
      extract: (b) => b.jobs_finished_by_state,
      missing: "zero",
    });
    expect(emptyCounts.hasData).toBe(false);
    expect(emptyCounts.series).toEqual([]);

    const nullRatioBuckets = [
      bucket(t0, { tokens_by_model: { "zero-denom": { total: 100, cache_hit_ratio: null } } }),
      bucket(t0 + 3600, { tokens_by_model: { "zero-denom": { total: 50, cache_hit_ratio: null } } }),
    ];
    const nullRatios = buildChartSeries({
      buckets: nullRatioBuckets,
      bucketS: 3600,
      extract: extractCacheHitRatios,
      missing: "gap",
    });
    expect(nullRatios.hasData).toBe(false);
    expect(nullRatios.series).toHaveLength(1);
    expect(nullRatios.series[0].stats).toEqual({ min: null, max: null, mean: null, median: null, count: 0 });
  });

  it("extracts token totals and cache hit ratios while keeping empty-value series with count 0 alongside active series", () => {
    const t0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    const buckets = [
      bucket(t0, {
        tokens_by_model: {
          "claude-sonnet": { total: 2400, cache_hit_ratio: 0.4 },
          "zero-denom": { total: 100, cache_hit_ratio: null },
        },
      }),
      bucket(t0 + 86400, {
        tokens_by_model: {
          "claude-sonnet": { total: 1200, cache_hit_ratio: 0.8 },
        },
      }),
    ];

    const totals = buildChartSeries({
      buckets,
      bucketS: 86400,
      extract: extractTokenTotals,
      missing: "zero",
      tzOffsetMinutes: 0,
    });
    expect(totals.hasData).toBe(true);
    expect(totals.series.map((s) => ({ label: s.label, stats: s.stats }))).toEqual([
      { label: "claude-sonnet", stats: { min: 1200, max: 2400, mean: 1800, median: 1800, count: 2 } },
      { label: "zero-denom", stats: { min: 0, max: 100, mean: 50, median: 50, count: 2 } },
    ]);

    const ratios = buildChartSeries({
      buckets,
      bucketS: 86400,
      extract: extractCacheHitRatios,
      missing: "gap",
      tzOffsetMinutes: 0,
    });
    expect(ratios.hasData).toBe(true);
    expect(ratios.series.map((s) => ({ label: s.label, stats: s.stats }))).toEqual([
      { label: "claude-sonnet", stats: { min: 0.4, max: 0.8, mean: expect.closeTo(0.6, 10), median: expect.closeTo(0.6, 10), count: 2 } },
      { label: "zero-denom", stats: { min: null, max: null, mean: null, median: null, count: 0 } },
    ]);
  });

  it("attaches optional tooltips from tooltipMap while keeping them absent otherwise", () => {
    const t0 = Date.UTC(2026, 10, 10, 0, 0, 0) / 1000;
    const result = buildChartSeries({
      buckets: [
        bucket(t0, {
          mean_attempt_duration_ms_by_project: {
            "/work/alpha": 1500,
            "Removed worktrees": 2500,
          },
        }),
      ],
      bucketS: 86400,
      extract: (b) => b.mean_attempt_duration_ms_by_project,
      missing: "gap",
      tzOffsetMinutes: 0,
      labelMap: { "/work/alpha": "alpha", "Removed worktrees": "Removed worktrees" },
      tooltipMap: { "/work/alpha": "/work/alpha" },
    });

    expect(result.series).toEqual([
      {
        key: "s0",
        label: "alpha",
        tooltip: "/work/alpha",
        color: expect.any(String),
        stats: { min: 1500, max: 1500, mean: 1500, median: 1500, count: 1 },
      },
      {
        key: "s1",
        label: "Removed worktrees",
        color: expect.any(String),
        stats: { min: 2500, max: 2500, mean: 2500, median: 2500, count: 1 },
      },
    ]);
  });
});
