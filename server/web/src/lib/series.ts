import type { StatsSeriesBucket } from "../api";

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"] as const;
const DAY_SECONDS = 86_400;

export const CHART_PALETTE = [
  "var(--color-primary)",
  "var(--color-success)",
  "var(--color-warning)",
  "#7c3aed",
  "#0891b2",
  "#be185d",
  "#4f46e5",
  "var(--color-muted-foreground)",
] as const;

export type SeriesKey = `s${number}`;

export type SeriesStats = {
  min: number | null;
  max: number | null;
  mean: number | null;
  median: number | null;
  count: number;
};

export type ChartSeriesMeta = {
  key: SeriesKey;
  label: string;
  tooltip?: string;
  color: string;
  stats: SeriesStats;
};

export type ChartRow = {
  start_s: number;
  label: string;
  fullLabel: string;
  [key: SeriesKey]: number | null;
};

export type ChartSeriesData = {
  rows: ChartRow[];
  series: ChartSeriesMeta[];
  hasData: boolean;
};

export type BuildChartSeriesOptions = {
  buckets: readonly StatsSeriesBucket[];
  bucketS: number;
  extract: (bucket: StatsSeriesBucket) => Readonly<Record<string, number | null | undefined>>;
  missing: "zero" | "gap";
  tzOffsetMinutes?: number;
  order?: readonly string[];
  labelMap?: Readonly<Record<string, string>>;
  tooltipMap?: Readonly<Record<string, string>>;
  colors?: Readonly<Record<string, string>>;
  includeLabels?: readonly string[];
};

function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

function localDate(startS: number, tzOffsetMinutes: number): Date {
  return new Date(startS * 1000 + tzOffsetMinutes * 60_000);
}

export function formatBucketLabel(startS: number, bucketS: number, tzOffsetMinutes = 0): string {
  const d = localDate(startS, tzOffsetMinutes);
  const month = MONTHS[d.getUTCMonth()] ?? "";
  const day = d.getUTCDate();
  if (bucketS >= DAY_SECONDS) {
    return `${month} ${day}`;
  }
  return `${month} ${day} ${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}`;
}

export function formatBucketFullLabel(startS: number, bucketS: number, tzOffsetMinutes = 0): string {
  const d = localDate(startS, tzOffsetMinutes);
  const datePart = `${d.getUTCFullYear()}-${pad2(d.getUTCMonth() + 1)}-${pad2(d.getUTCDate())}`;
  if (bucketS >= DAY_SECONDS) {
    return datePart;
  }
  return `${datePart} ${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}`;
}

/**
 * Computes Min, Max, Mean, Median, and Count from bucket values.
 * Zeros count as valid values; null, undefined, and non-finite gaps are ignored.
 */
export function computeSeriesStats(values: readonly (number | null | undefined)[]): SeriesStats {
  const present: number[] = [];
  for (const value of values) {
    if (typeof value === "number" && Number.isFinite(value)) {
      present.push(value);
    }
  }
  if (present.length === 0) {
    return { min: null, max: null, mean: null, median: null, count: 0 };
  }
  present.sort((a, b) => a - b);
  const count = present.length;
  const sum = present.reduce((acc, value) => acc + value, 0);
  const mid = Math.floor(count / 2);
  const median = count % 2 === 1 ? present[mid] : (present[mid - 1] + present[mid]) / 2;
  return {
    min: present[0],
    max: present[count - 1],
    mean: sum / count,
    median,
    count,
  };
}

export function extractTokenTotals(bucket: StatsSeriesBucket): Record<string, number> {
  const out: Record<string, number> = Object.create(null);
  for (const model of Object.keys(bucket.tokens_by_model)) {
    out[model] = bucket.tokens_by_model[model].total;
  }
  return out;
}

export function extractCacheHitRatios(bucket: StatsSeriesBucket): Record<string, number | null> {
  const out: Record<string, number | null> = Object.create(null);
  for (const model of Object.keys(bucket.tokens_by_model)) {
    out[model] = bucket.tokens_by_model[model].cache_hit_ratio;
  }
  return out;
}

function orderLabels(discovered: ReadonlySet<string>, order?: readonly string[]): string[] {
  const ordered: string[] = [];
  const seen = new Set<string>();
  if (order) {
    for (const label of order) {
      if (discovered.has(label) && !seen.has(label)) {
        ordered.push(label);
        seen.add(label);
      }
    }
  }
  const remaining = Array.from(discovered)
    .filter((label) => !seen.has(label))
    .sort((a, b) => a.localeCompare(b));
  return [...ordered, ...remaining];
}

export function buildChartSeries(options: BuildChartSeriesOptions): ChartSeriesData {
  const { buckets, bucketS, extract, missing, order, labelMap, tooltipMap, colors, includeLabels } = options;
  const tzOffsetMinutes = options.tzOffsetMinutes ?? (-new Date().getTimezoneOffset() || 0);

  if (buckets.length === 0) {
    return { rows: [], series: [], hasData: false };
  }

  const extractedMaps = buckets.map((bucket) => extract(bucket));
  const labelSet = new Set<string>();
  if (includeLabels) {
    for (const label of includeLabels) {
      labelSet.add(label);
    }
  }

  let hasObservedValue = false;
  for (const map of extractedMaps) {
    for (const rawLabel of Object.keys(map)) {
      labelSet.add(rawLabel);
      const value = map[rawLabel];
      if (typeof value === "number" && Number.isFinite(value)) {
        hasObservedValue = true;
      }
    }
  }

  const rawLabels = orderLabels(labelSet, order);
  const descriptors = rawLabels.map((rawLabel, index) => {
    const key: SeriesKey = `s${index}`;
    const label = labelMap && Object.hasOwn(labelMap, rawLabel) ? labelMap[rawLabel] : rawLabel;
    const tooltip = tooltipMap && Object.hasOwn(tooltipMap, rawLabel) ? tooltipMap[rawLabel] : undefined;
    const color = colors && Object.hasOwn(colors, rawLabel) ? colors[rawLabel] : CHART_PALETTE[index % CHART_PALETTE.length];
    return { rawLabel, key, label, tooltip, color };
  });

  const valuesBySeries = new Map<SeriesKey, (number | null)[]>();
  for (const descriptor of descriptors) {
    valuesBySeries.set(descriptor.key, []);
  }

  const rows: ChartRow[] = buckets.map((bucket, bucketIndex) => {
    const map = extractedMaps[bucketIndex];
    const row: ChartRow = {
      start_s: bucket.start_s,
      label: formatBucketLabel(bucket.start_s, bucketS, tzOffsetMinutes),
      fullLabel: formatBucketFullLabel(bucket.start_s, bucketS, tzOffsetMinutes),
    };
    for (const descriptor of descriptors) {
      const rawValue = Object.hasOwn(map, descriptor.rawLabel) ? map[descriptor.rawLabel] : undefined;
      const plotted = typeof rawValue === "number" && Number.isFinite(rawValue) ? rawValue : missing === "zero" && hasObservedValue ? 0 : null;
      row[descriptor.key] = plotted;
      valuesBySeries.get(descriptor.key)?.push(plotted);
    }
    return row;
  });

  const series: ChartSeriesMeta[] = descriptors.map((descriptor) => ({
    key: descriptor.key,
    label: descriptor.label,
    ...(descriptor.tooltip !== undefined ? { tooltip: descriptor.tooltip } : {}),
    color: descriptor.color,
    stats: computeSeriesStats(valuesBySeries.get(descriptor.key) ?? []),
  }));

  const hasData = hasObservedValue && series.some((item) => item.stats.count > 0);
  return { rows, series, hasData };
}
