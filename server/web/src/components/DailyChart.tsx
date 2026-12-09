import { useRef, useState } from "react";

export type Day = { day: string; succeeded: number; failed: number };

export type DailyChartProps = {
  days: Day[];
  windowDays?: number;
};

const CHART_WIDTH = 600;
const CHART_HEIGHT = 160;
const CHART_LABEL_HEIGHT = 20;
const Y_AXIS_WIDTH = 40;
const PLOT_TOP = 10;
const PLOT_BOTTOM = CHART_HEIGHT - CHART_LABEL_HEIGHT;
const PLOT_HEIGHT = PLOT_BOTTOM - PLOT_TOP;
const PLOT_WIDTH = CHART_WIDTH - Y_AXIS_WIDTH;
const MAX_BAR_WIDTH = 40;

/**
 * Formats like Python's `f"{value:.{digits}f}"`, which rounds exact ties to even where `toFixed` rounds them up.
 * Domain: finite, non-negative values below 1e21. `toFixed` switches to exponent notation from 1e21, and a
 * negative value would break the tie check.
 */
export function fixed(value: number, digits: number): string {
  const rounded = value.toFixed(digits);
  const exact = value.toFixed(100);
  const cut = exact.indexOf(".") + 1 + digits;
  const isTie = exact[cut] === "5" && /^0*$/.test(exact.slice(cut + 1));
  if (!isTie || Number(rounded[rounded.length - 1]) % 2 === 0) return rounded;
  return exact.slice(0, digits === 0 ? cut - 1 : cut);
}

function localDateString(timeMs: number, tzOffsetMinutes: number): string {
  const localMs = timeMs + tzOffsetMinutes * 60_000;
  const d = new Date(localMs);
  const yyyy = d.getUTCFullYear();
  const mm = String(d.getUTCMonth() + 1).padStart(2, "0");
  const dd = String(d.getUTCDate()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd}`;
}

export function fillDays(daily: Record<string, { succeeded: number; failed: number }>, windowDays: number, now: number, tzOffsetMinutes: number): Day[] {
  const startMs = now - windowDays * 24 * 60 * 60 * 1000;
  const daySet = new Set<string>();

  for (let i = 0; i <= windowDays; i++) {
    daySet.add(localDateString(startMs + i * 86_400_000, tzOffsetMinutes));
  }

  for (const k of Object.keys(daily)) {
    daySet.add(k);
  }

  const sortedKeys = Array.from(daySet).sort((a, b) => a.localeCompare(b));
  return sortedKeys.map((key) => ({
    day: key,
    succeeded: daily[key]?.succeeded ?? 0,
    failed: daily[key]?.failed ?? 0,
  }));
}

export function niceTicks(max: number): number[] {
  const effectiveMax = Math.max(max || 0, 1);
  const exponent = Math.floor(Math.log10(effectiveMax));
  const steps: number[] = [];
  for (let exp = Math.max(0, exponent - 1); exp <= exponent + 2; exp++) {
    for (const factor of [1, 2, 5]) {
      steps.push(factor * 10 ** exp);
    }
  }
  steps.sort((a, b) => a - b);

  let chosenStep = steps[steps.length - 1];
  for (const step of steps) {
    if (Math.ceil(effectiveMax / step) <= 4) {
      chosenStep = step;
      break;
    }
  }

  const k = Math.max(2, Math.ceil(effectiveMax / chosenStep));
  const ticks: number[] = [];
  for (let i = 0; i <= k; i++) {
    ticks.push(i * chosenStep);
  }
  return ticks;
}

function formatTick(val: number): string {
  if (val < 10_000) return val.toLocaleString();
  return new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 }).format(val);
}

function formatShortDate(dateStr: string): string {
  const [y, m, d] = dateStr.split("-").map(Number);
  if (!Number.isFinite(y) || !Number.isFinite(m) || !Number.isFinite(d)) {
    return dateStr;
  }
  const date = new Date(Date.UTC(y, m - 1, d));
  return new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", timeZone: "UTC" }).format(date);
}

export function getXLabels(days: Day[], windowDays: number): { index: number; text: string }[] {
  if (days.length === 0) return [];
  const labels: { index: number; text: string }[] = [];

  if (windowDays === 1 || days.length <= 8) {
    for (let i = 0; i < days.length; i++) {
      labels.push({ index: i, text: formatShortDate(days[i].day) });
    }
  } else if (windowDays === 365 || days.length > 35) {
    for (let i = 0; i < days.length; i++) {
      if (days[i].day.endsWith("-01")) {
        labels.push({ index: i, text: formatShortDate(days[i].day) });
      }
    }
  } else {
    for (let i = 0; i < days.length; i++) {
      if (i % 7 === 0) {
        labels.push({ index: i, text: formatShortDate(days[i].day) });
      }
    }
  }
  return labels;
}

export function DailyChart({ days, windowDays = 7 }: DailyChartProps) {
  const [hoveredIndex, setHoveredIndex] = useState<number | null>(null);
  const [focusedIndex, setFocusedIndex] = useState<number | null>(null);
  const [rovingIndex, setRovingIndex] = useState<number>(0);
  const groupRefs = useRef<(SVGGElement | null)[]>([]);

  if (days.length === 0) return null;

  const maxCount = Math.max(...days.map((d) => d.succeeded + d.failed), 0);
  const ticks = niceTicks(maxCount);
  const maxTick = ticks[ticks.length - 1];

  const slot = PLOT_WIDTH / days.length;
  const barWidth = Math.max(1, Math.min(MAX_BAR_WIDTH, slot * 0.7));

  const xLabels = getXLabels(days, windowDays);
  const isRoving = windowDays === 365 || days.length > 31;
  const effectiveRovingIndex = Math.max(0, Math.min(rovingIndex, days.length - 1));

  const activeIndex = hoveredIndex ?? focusedIndex;
  const activeDay = activeIndex !== null ? days[activeIndex] : null;

  const label = `Daily jobs finished, ${days[0].day} to ${days[days.length - 1].day}: succeeded and failed`;

  const handleKeyDown = (e: React.KeyboardEvent, index: number) => {
    let targetIndex: number | null = null;
    if (e.key === "ArrowRight") {
      targetIndex = Math.min(days.length - 1, index + 1);
    } else if (e.key === "ArrowLeft") {
      targetIndex = Math.max(0, index - 1);
    } else if (e.key === "Home") {
      targetIndex = 0;
    } else if (e.key === "End") {
      targetIndex = days.length - 1;
    }

    if (targetIndex !== null) {
      e.preventDefault();
      if (isRoving) setRovingIndex(targetIndex);
      setFocusedIndex(targetIndex);
      groupRefs.current[targetIndex]?.focus();
    }
  };

  const activeCenterX = activeIndex !== null ? Y_AXIS_WIDTH + activeIndex * slot + slot / 2 : 0;
  const tooltipLeftPercent = Math.max(12, Math.min(88, (activeCenterX / CHART_WIDTH) * 100));

  return (
    <div className="relative flex w-full flex-col gap-2">
      <div className="flex w-full items-center gap-4 text-sm text-muted-foreground" aria-hidden="true">
        <span className="flex items-center gap-1.5">
          <span className="size-2.5 rounded-sm bg-primary" /> Succeeded
        </span>
        <span className="flex items-center gap-1.5">
          <span className="size-2.5 rounded-sm bg-destructive" /> Failed
        </span>
      </div>

      {activeDay && (
        <div
          role="tooltip"
          className="pointer-events-none absolute top-0 z-10 rounded-md border border-border bg-popover px-3 py-1.5 text-xs text-popover-foreground shadow-md tabular-nums"
          style={{
            left: `${tooltipLeftPercent}%`,
            transform: "translateX(-50%)",
          }}
        >
          <span className="font-medium">{activeDay.day}: </span>
          <span className="font-medium text-primary">{activeDay.succeeded} succeeded</span>
          <span>, </span>
          <span className="font-medium text-destructive">{activeDay.failed} failed</span>
        </div>
      )}

      {/* biome-ignore lint/a11y/useSemanticElements: SVG chart container represents a named group */}
      <svg role="group" aria-label={label} viewBox={`0 0 ${CHART_WIDTH} ${CHART_HEIGHT}`} className="w-full overflow-visible">
        <title>{label}</title>

        {/* Y-axis gridlines and labels */}
        {ticks.map((val) => {
          const y = PLOT_BOTTOM - (val / maxTick) * PLOT_HEIGHT;
          return (
            <g key={val} className="text-muted-foreground">
              <line x1={Y_AXIS_WIDTH} x2={CHART_WIDTH} y1={y} y2={y} className="stroke-border/50" strokeDasharray={val === 0 ? undefined : "3 3"} />
              <text x={Y_AXIS_WIDTH - 6} y={y + 3.5} textAnchor="end" className="fill-muted-foreground text-[10px]">
                {formatTick(val)}
              </text>
            </g>
          );
        })}

        {/* X-axis baseline */}
        <line x1={Y_AXIS_WIDTH} x2={CHART_WIDTH} y1={PLOT_BOTTOM} y2={PLOT_BOTTOM} className="stroke-border" />

        {/* Day bar groups */}
        {days.map((d, index) => {
          const x = Y_AXIS_WIDTH + index * slot + (slot - barWidth) / 2;
          const succeededHeight = (d.succeeded / maxTick) * PLOT_HEIGHT;
          const failedHeight = (d.failed / maxTick) * PLOT_HEIGHT;
          const tabIndex = isRoving ? (index === effectiveRovingIndex ? 0 : -1) : 0;
          const isSelected = index === activeIndex;

          return (
            // biome-ignore lint/a11y/noInteractiveElementToNoninteractiveRole: bar group is focusable for chart tooltip inspection
            <g
              key={d.day}
              ref={(el) => {
                groupRefs.current[index] = el;
              }}
              role="img"
              tabIndex={tabIndex}
              aria-label={`${d.day}: ${d.succeeded} succeeded, ${d.failed} failed`}
              className="cursor-pointer outline-none focus-visible:outline focus-visible:outline-2 focus-visible:outline-ring"
              onMouseEnter={() => setHoveredIndex(index)}
              onMouseLeave={() => setHoveredIndex(null)}
              onFocus={() => {
                setFocusedIndex(index);
                if (isRoving) setRovingIndex(index);
              }}
              onBlur={() => setFocusedIndex(null)}
              onKeyDown={(e) => handleKeyDown(e, index)}
            >
              {/* Invisible full-height hit area */}
              <rect x={Y_AXIS_WIDTH + index * slot} y={PLOT_TOP} width={slot} height={PLOT_HEIGHT} fill="transparent" />
              {isSelected && <rect x={Y_AXIS_WIDTH + index * slot} y={PLOT_TOP} width={slot} height={PLOT_HEIGHT} className="fill-muted/20" />}
              {succeededHeight > 0 && <rect x={x} y={PLOT_BOTTOM - succeededHeight} width={barWidth} height={succeededHeight} className="fill-primary" />}
              {failedHeight > 0 && <rect x={x} y={PLOT_BOTTOM - succeededHeight - failedHeight} width={barWidth} height={failedHeight} className="fill-destructive" />}
            </g>
          );
        })}

        {/* X-axis labels */}
        {xLabels.map(({ index, text }) => {
          const centerX = Y_AXIS_WIDTH + index * slot + slot / 2;
          return (
            <text key={days[index].day} x={centerX} y={CHART_HEIGHT - 3} textAnchor="middle" className="fill-muted-foreground text-[10px]">
              {text}
            </text>
          );
        })}
      </svg>

      <table aria-label="Daily jobs finished" className="sr-only">
        <thead>
          <tr>
            <th scope="col">Day</th>
            <th scope="col">Succeeded</th>
            <th scope="col">Failed</th>
          </tr>
        </thead>
        <tbody>
          {days.map((d) => (
            <tr key={d.day}>
              <td>{d.day}</td>
              <td>{d.succeeded}</td>
              <td>{d.failed}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
