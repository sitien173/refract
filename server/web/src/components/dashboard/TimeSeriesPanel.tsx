import type * as React from "react";
import { useMemo, useRef, useState } from "react";
import { Area, AreaChart, Bar, BarChart, CartesianGrid, Line, LineChart, XAxis, YAxis } from "recharts";
import { type ChartConfig, ChartContainer, ChartTooltip, ChartTooltipContent } from "@/components/ui/chart";
import { fixed } from "../../lib/format";
import type { ChartRow, ChartSeriesData, ChartSeriesMeta } from "../../lib/series";
import { LegendTable } from "./LegendTable";
import { Panel } from "./Panel";

export type TimeSeriesVariant = "line" | "stacked-area" | "stacked-bar";

export type TimeSeriesPanelProps = {
  title: string;
  description?: string;
  variant: TimeSeriesVariant;
  data: ChartSeriesData | null;
  rangeLabel?: string | null;
  error?: string | null;
  loading?: boolean;
  formatValue?: (value: number) => string;
  yTickFormatter?: (value: number) => string;
  yDomain?: [number | "auto" | "dataMin" | "dataMax", number | "auto" | "dataMin" | "dataMax"];
  initialDimension?: { width: number; height: number };
  className?: string;
};

const CHART_MARGIN = { top: 8, right: 8, bottom: 0, left: 0 };
const DEFAULT_INITIAL_DIMENSION = { width: 320, height: 192 };

function defaultFormatValue(value: number): string {
  return Number.isInteger(value) ? value.toLocaleString() : fixed(value, 2);
}

function buildPointAriaLabel(row: ChartRow, series: readonly ChartSeriesMeta[], format: (value: number) => string): string {
  const parts = series.map((item) => {
    const value = row[item.key];
    return `${item.label}: ${value == null ? "-" : format(value)}`;
  });
  return `${row.fullLabel}: ${parts.join(", ")}`;
}

export function TimeSeriesPanel({
  title,
  description,
  variant,
  data,
  rangeLabel,
  error,
  loading = false,
  formatValue = defaultFormatValue,
  yTickFormatter,
  yDomain,
  initialDimension = DEFAULT_INITIAL_DIMENSION,
  className,
}: TimeSeriesPanelProps) {
  const [focusedIndex, setFocusedIndex] = useState<number | null>(null);
  const [rovingIndex, setRovingIndex] = useState(0);
  const pointRefs = useRef<(HTMLButtonElement | null)[]>([]);

  const config = useMemo<ChartConfig>(() => {
    const next: ChartConfig = {};
    if (!data) return next;
    for (const item of data.series) {
      next[item.key] = { label: item.label, color: item.color };
    }
    return next;
  }, [data]);

  const rows = data?.rows ?? [];
  const series = data?.series ?? [];
  const hasResponse = data !== null;
  const effectiveRovingIndex = rows.length > 0 ? Math.max(0, Math.min(rovingIndex, rows.length - 1)) : 0;
  const activeFocusedRow = focusedIndex !== null && focusedIndex < rows.length ? rows[focusedIndex] : null;

  const handlePointKeyDown = (event: React.KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (event.key === "Escape") {
      event.preventDefault();
      setFocusedIndex(null);
      return;
    }

    let targetIndex: number | null = null;
    if (event.key === "ArrowRight") {
      targetIndex = Math.min(rows.length - 1, index + 1);
    } else if (event.key === "ArrowLeft") {
      targetIndex = Math.max(0, index - 1);
    } else if (event.key === "Home") {
      targetIndex = 0;
    } else if (event.key === "End") {
      targetIndex = rows.length - 1;
    }

    if (targetIndex !== null) {
      event.preventDefault();
      setRovingIndex(targetIndex);
      setFocusedIndex(targetIndex);
      pointRefs.current[targetIndex]?.focus();
    }
  };

  const tooltipContent = (
    <ChartTooltipContent
      labelFormatter={(value, payload) => {
        const firstPayload = payload?.[0]?.payload as ChartRow | undefined;
        return firstPayload?.fullLabel ?? String(value ?? "");
      }}
      formatter={(value, name, item) => {
        const key = String(item.dataKey ?? name);
        const seriesMeta = series.find((entry) => entry.key === key);
        const formatted = typeof value === "number" ? formatValue(value) : String(value);
        return (
          <div className="flex flex-1 items-center justify-between gap-3 leading-none">
            <span className="inline-flex items-center gap-1.5 text-muted-foreground">
              <span aria-hidden="true" className="size-2 shrink-0 rounded-[2px]" style={{ backgroundColor: seriesMeta?.color ?? item.color }} />
              <span>{seriesMeta?.tooltip ?? seriesMeta?.label ?? String(name)}</span>
            </span>
            <span className="font-mono font-medium text-foreground tabular-nums">{formatted}</span>
          </div>
        );
      }}
    />
  );

  const renderChart = () => {
    const commonAxis = (
      <>
        <CartesianGrid vertical={false} strokeDasharray="3 3" />
        <XAxis dataKey="label" tickLine={false} axisLine={false} tickMargin={6} minTickGap={24} />
        <YAxis tickLine={false} axisLine={false} width={44} tickFormatter={yTickFormatter} domain={yDomain} />
        <ChartTooltip content={tooltipContent} />
      </>
    );

    if (variant === "stacked-area") {
      return (
        <AreaChart data={rows} accessibilityLayer={false} margin={CHART_MARGIN}>
          {commonAxis}
          {series.map((item) => (
            <Area
              key={item.key}
              type="monotone"
              dataKey={item.key}
              name={item.key}
              stackId="stack"
              stroke={`var(--color-${item.key})`}
              fill={`var(--color-${item.key})`}
              fillOpacity={0.22}
              strokeWidth={1.5}
              isAnimationActive={false}
            />
          ))}
        </AreaChart>
      );
    }

    if (variant === "stacked-bar") {
      return (
        <BarChart data={rows} accessibilityLayer={false} margin={CHART_MARGIN}>
          {commonAxis}
          {series.map((item) => (
            <Bar key={item.key} dataKey={item.key} name={item.key} stackId="stack" fill={`var(--color-${item.key})`} isAnimationActive={false} />
          ))}
        </BarChart>
      );
    }

    return (
      <LineChart data={rows} accessibilityLayer={false} margin={CHART_MARGIN}>
        {commonAxis}
        {series.map((item) => (
          <Line
            key={item.key}
            type="monotone"
            dataKey={item.key}
            name={item.key}
            stroke={`var(--color-${item.key})`}
            strokeWidth={1.75}
            dot={false}
            activeDot={{ r: 3 }}
            connectNulls={false}
            isAnimationActive={false}
          />
        ))}
      </LineChart>
    );
  };

  return (
    <Panel title={title} description={description} rangeLabel={rangeLabel} error={error} hasData={hasResponse} loading={loading} className={className}>
      {data && !data.hasData && <p className="py-6 text-center text-xs text-muted-foreground">No data in this window</p>}
      {data?.hasData && (
        <>
          <div className="relative min-w-0">
            {activeFocusedRow && (
              <div
                role="tooltip"
                className="pointer-events-none absolute top-1 left-1/2 z-10 max-w-full -translate-x-1/2 rounded-md border border-border bg-popover px-2.5 py-1.5 text-xs text-popover-foreground shadow-popover tabular-nums"
              >
                <div className="font-medium">{activeFocusedRow.fullLabel}</div>
                <div className="mt-0.5 flex flex-wrap gap-x-3 gap-y-0.5">
                  {series.map((item) => {
                    const value = activeFocusedRow[item.key];
                    return (
                      <span key={item.key} className="inline-flex items-center gap-1">
                        <span aria-hidden="true" className="size-2 shrink-0 rounded-[2px]" style={{ backgroundColor: item.color }} />
                        <span>
                          {item.tooltip ?? item.label}: {value == null ? "-" : formatValue(value)}
                        </span>
                      </span>
                    );
                  })}
                </div>
              </div>
            )}

            <ChartContainer config={config} initialDimension={initialDimension} className="aspect-auto h-48 w-full min-w-0">
              {renderChart()}
            </ChartContainer>

            {/* biome-ignore lint/a11y/useSemanticElements: keyboard point overlay represents a named group of chart bucket points */}
            <div role="group" aria-label={`${title} data points`} className="pointer-events-none absolute inset-y-2 right-2 left-11 flex">
              {rows.map((row, index) => (
                <button
                  key={row.start_s}
                  ref={(el) => {
                    pointRefs.current[index] = el;
                  }}
                  type="button"
                  tabIndex={index === effectiveRovingIndex ? 0 : -1}
                  aria-label={buildPointAriaLabel(row, series, formatValue)}
                  className="pointer-events-none h-full min-w-0 flex-1 border-0 bg-transparent p-0 outline-none focus-visible:bg-primary/10 focus-visible:ring-1 focus-visible:ring-ring focus-visible:ring-inset"
                  onFocus={() => {
                    setFocusedIndex(index);
                    setRovingIndex(index);
                  }}
                  onBlur={() => setFocusedIndex(null)}
                  onKeyDown={(event) => handlePointKeyDown(event, index)}
                />
              ))}
            </div>
          </div>

          <LegendTable ariaLabel={`${title} legend`} series={series} formatValue={formatValue} />

          <table aria-label={`${title} data`} className="sr-only">
            <thead>
              <tr>
                <th scope="col">Time</th>
                {series.map((item) => (
                  <th key={item.key} scope="col">
                    {item.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => (
                <tr key={row.start_s}>
                  <td>{row.fullLabel}</td>
                  {series.map((item) => {
                    const value = row[item.key];
                    return <td key={item.key}>{value == null ? "-" : formatValue(value)}</td>;
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
    </Panel>
  );
}
