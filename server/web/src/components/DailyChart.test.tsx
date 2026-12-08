import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { DailyChart, fillDays, fixed, getXLabels, niceTicks } from "./DailyChart";

describe("fixed", () => {
  it("formats fixed-point numbers like Python, rounding exact ties to even", () => {
    // Expected strings checked with python3: f"{x:.Nf}".
    expect(fixed(0.125, 2)).toBe("0.12");
    expect(fixed(0.375, 2)).toBe("0.38");
    expect(fixed(2.675, 2)).toBe("2.67");
    expect(fixed(0.5, 0)).toBe("0");
    expect(fixed(1.5, 0)).toBe("2");
    expect(fixed(9.5, 0)).toBe("10");
    expect(fixed(0.25, 1)).toBe("0.2");
    expect(fixed(0, 2)).toBe("0.00");
  });
});

describe("fillDays", () => {
  it("fills missing days with zeros across the local date window and unions outside keys", () => {
    // 2026-11-10T12:00:00Z with tzOffset = 0 (UTC).
    // Window = 1 day: local range is 2026-11-09 to 2026-11-10.
    const now = Date.UTC(2026, 10, 10, 12, 0, 0); // Month is 0-indexed (10 = November)
    const daily = {
      "2026-11-10": { succeeded: 3, failed: 1 },
      "2026-11-05": { succeeded: 1, failed: 0 }, // outside range
    };
    const days = fillDays(daily, 1, now, 0);
    expect(days).toEqual([
      { day: "2026-11-05", succeeded: 1, failed: 0 },
      { day: "2026-11-09", succeeded: 0, failed: 0 },
      { day: "2026-11-10", succeeded: 3, failed: 1 },
    ]);
  });

  it("handles 7-day window with timezone offset", () => {
    // 2026-11-10T20:00:00Z with tzOffset = +300 minutes (+5h) -> local time 2026-11-11 01:00.
    // 7 days earlier is 2026-11-04 01:00.
    const now = Date.UTC(2026, 10, 10, 20, 0, 0);
    const days = fillDays({}, 7, now, 300);
    expect(days).toHaveLength(8);
    expect(days[0].day).toBe("2026-11-04");
    expect(days[7].day).toBe("2026-11-11");
    expect(days.every((d) => d.succeeded === 0 && d.failed === 0)).toBe(true);
  });

  it("handles negative timezone offset and exact local midnight", () => {
    // 2026-11-10T02:00:00Z with tzOffset = -480 minutes (-8h, Pacific) -> local time 2026-11-09 18:00.
    const nowNegative = Date.UTC(2026, 10, 10, 2, 0, 0);
    const daysNeg = fillDays({}, 1, nowNegative, -480);
    expect(daysNeg).toHaveLength(2);
    expect(daysNeg[0].day).toBe("2026-11-08");
    expect(daysNeg[1].day).toBe("2026-11-09");

    // Exactly at local midnight
    const nowMidnight = Date.UTC(2026, 10, 10, 0, 0, 0);
    const daysMidnight = fillDays({}, 1, nowMidnight, 0);
    expect(daysMidnight).toHaveLength(2);
    expect(daysMidnight[0].day).toBe("2026-11-09");
    expect(daysMidnight[1].day).toBe("2026-11-10");
  });

  it("produces exactly 31 keys for 30-day window and 366 keys for 365-day window", () => {
    const now = Date.UTC(2026, 10, 10, 12, 0, 0);
    const days30 = fillDays({}, 30, now, 0);
    expect(days30).toHaveLength(31);

    const days365 = fillDays({}, 365, now, 0);
    expect(days365).toHaveLength(366);
  });
});

describe("niceTicks", () => {
  it("falls back to 1 when max is zero or negative and returns 3 to 5 ticks from 0", () => {
    const ticks0 = niceTicks(0);
    expect(ticks0[0]).toBe(0);
    expect(ticks0.length).toBeGreaterThanOrEqual(3);
    expect(ticks0.length).toBeLessThanOrEqual(5);
    expect(ticks0[ticks0.length - 1]).toBeGreaterThanOrEqual(1);
  });

  it("picks 1, 2, 5 * 10^n steps and covers various max values", () => {
    for (const max of [1, 2, 3, 4, 5, 8, 10, 15, 20, 50, 100, 250, 1000]) {
      const ticks = niceTicks(max);
      expect(ticks[0]).toBe(0);
      expect(ticks.length).toBeGreaterThanOrEqual(3);
      expect(ticks.length).toBeLessThanOrEqual(5);
      expect(ticks[ticks.length - 1]).toBeGreaterThanOrEqual(max);
      const step = ticks[1] - ticks[0];
      for (let i = 1; i < ticks.length; i++) {
        expect(ticks[i] - ticks[i - 1]).toBe(step);
      }
      const exp = Math.floor(Math.log10(step));
      const factor = Math.round(step / 10 ** exp);
      expect([1, 2, 5]).toContain(factor);
    }
  });
});

describe("getXLabels", () => {
  it("labels each day for 1-day window", () => {
    const days = [
      { day: "2026-11-09", succeeded: 0, failed: 0 },
      { day: "2026-11-10", succeeded: 0, failed: 0 },
    ];
    const labels = getXLabels(days, 1);
    expect(labels.map((l) => l.text)).toEqual(["Nov 9", "Nov 10"]);
  });

  it("labels every day when range has at most 8 days", () => {
    const days = Array.from({ length: 8 }, (_, i) => ({
      day: `2026-11-0${i + 1}`,
      succeeded: 0,
      failed: 0,
    }));
    const labels = getXLabels(days, 7);
    expect(labels).toHaveLength(8);
    expect(labels[0].text).toBe("Nov 1");
    expect(labels[7].text).toBe("Nov 8");
  });

  it("thins labels about weekly for 30 days", () => {
    const days = Array.from({ length: 31 }, (_, i) => ({
      day: `2026-10-${String(i + 1).padStart(2, "0")}`,
      succeeded: 0,
      failed: 0,
    }));
    const labels = getXLabels(days, 30);
    expect(labels.length).toBe(5); // indices 0, 7, 14, 21, 28
    expect(labels[0].text).toBe("Oct 1");
    expect(labels[1].text).toBe("Oct 8");
  });

  it("thins labels monthly for 365 days (first day of each month)", () => {
    const days: { day: string; succeeded: number; failed: number }[] = [];
    // Nov 11, 2025 to Nov 11, 2026
    const start = new Date(Date.UTC(2025, 10, 11));
    for (let i = 0; i < 366; i++) {
      const d = new Date(start.getTime() + i * 86400000);
      const str = `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}-${String(d.getUTCDate()).padStart(2, "0")}`;
      days.push({ day: str, succeeded: 0, failed: 0 });
    }
    const labels = getXLabels(days, 365);
    expect(labels.length).toBe(12); // Dec 1, Jan 1, ..., Nov 1
    expect(labels.every((l) => days[l.index].day.endsWith("-01"))).toBe(true);
  });
});

describe("DailyChart component", () => {
  it("renders axes, gridlines, and sr-only table fallback even when all days are zero", () => {
    const zeroDays = [
      { day: "2026-11-09", succeeded: 0, failed: 0 },
      { day: "2026-11-10", succeeded: 0, failed: 0 },
    ];
    render(<DailyChart days={zeroDays} windowDays={1} />);
    const svg = screen.getByRole("group", { name: /Daily jobs finished/ });
    expect(svg).toBeInTheDocument();
    expect(within(svg).getByText("0")).toBeInTheDocument();
    expect(within(svg).getByText("1")).toBeInTheDocument();
    expect(within(svg).getByText("2")).toBeInTheDocument();
    expect(within(svg).getByText("Nov 9")).toBeInTheDocument();
    expect(within(svg).getByText("Nov 10")).toBeInTheDocument();

    const table = screen.getByRole("table", { name: "Daily jobs finished" });
    expect(within(table).getAllByRole("row")).toHaveLength(3);
  });

  it("formats large tick numbers compactly", () => {
    const bigDays = [
      { day: "2026-11-09", succeeded: 1_000_000, failed: 0 },
      { day: "2026-11-10", succeeded: 500_000, failed: 0 },
    ];
    render(<DailyChart days={bigDays} windowDays={1} />);
    const svg = screen.getByRole("group", { name: /Daily jobs finished/ });
    expect(within(svg).getByText("1M")).toBeInTheDocument();
  });

  it("shows tooltip on focus with date, succeeded, and failed counts, and hides on blur", () => {
    const days = [
      { day: "2026-11-09", succeeded: 5, failed: 2 },
      { day: "2026-11-10", succeeded: 8, failed: 0 },
    ];
    render(<DailyChart days={days} windowDays={1} />);
    const bar0 = screen.getByRole("img", { name: "2026-11-09: 5 succeeded, 2 failed" });
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    fireEvent.focus(bar0);
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip).toBeInTheDocument();
    expect(tooltip).toHaveTextContent("2026-11-09: 5 succeeded, 2 failed");

    fireEvent.blur(bar0);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("shows tooltip on mouse hover and hides on mouse leave", () => {
    const days = [{ day: "2026-11-09", succeeded: 3, failed: 1 }];
    render(<DailyChart days={days} windowDays={1} />);
    const bar = screen.getByRole("img", { name: "2026-11-09: 3 succeeded, 1 failed" });

    fireEvent.mouseEnter(bar);
    expect(screen.getByRole("tooltip")).toHaveTextContent("2026-11-09");
    fireEvent.mouseLeave(bar);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("uses roving tabindex with one tab stop, arrows, Home, End, and bounds clamping for 365 days", () => {
    const days = Array.from({ length: 366 }, (_, i) => ({
      day: `day-${i}`,
      succeeded: i,
      failed: 0,
    }));
    const { container } = render(<DailyChart days={days} windowDays={365} />);
    const tabStops = container.querySelectorAll('g[tabindex="0"]');
    expect(tabStops).toHaveLength(1);

    const first = screen.getByRole("img", { name: "day-0: 0 succeeded, 0 failed" });
    const second = screen.getByRole("img", { name: "day-1: 1 succeeded, 0 failed" });
    const last = screen.getByRole("img", { name: "day-365: 365 succeeded, 0 failed" });

    fireEvent.focus(first);
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-0");

    // Arrow keys
    fireEvent.keyDown(first, { key: "ArrowRight" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-1");

    fireEvent.keyDown(second, { key: "ArrowLeft" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-0");

    // Left arrow at start clamps to 0
    fireEvent.keyDown(first, { key: "ArrowLeft" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-0");

    // End key moves to last day
    fireEvent.keyDown(first, { key: "End" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-365");

    // Right arrow at end clamps to last
    fireEvent.keyDown(last, { key: "ArrowRight" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-365");

    // Home key moves back to first day
    fireEvent.keyDown(last, { key: "Home" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("day-0");
  });
});
