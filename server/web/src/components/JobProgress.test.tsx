import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { RunStats, Telemetry, TranscriptRow } from "../transcript/reduce";
import { JobProgress, type JobProgressProps } from "./JobProgress";

const START = "2026-01-01T00:00:00Z";
const at = (seconds: number) => new Date(Date.parse(START) + seconds * 1000).toISOString();

const telemetry = (over: Partial<Telemetry> = {}): Telemetry => ({
  context_used: null,
  context_window: null,
  input: null,
  output: null,
  cache_read: null,
  cache_write: null,
  ...over,
});
const stats = (over: Partial<RunStats> = {}): RunStats => ({
  toolCount: 0,
  turnCount: 0,
  telemetry: null,
  costUsd: null,
  numTurns: null,
  totalCostUsd: null,
  lastAttempt: null,
  attempt: 1,
  targetCount: null,
  currentStep: null,
  ...over,
});
const detail = (over: Partial<JobProgressProps["detail"]> = {}): JobProgressProps["detail"] => ({
  state: "running",
  started_at: START,
  finished_at: null,
  timeout_s: 100,
  target_count: null,
  ...over,
});
const step = (over: Partial<TranscriptRow>): TranscriptRow => ({ id: "tool-0", attempt: 1, kind: "tool", text: "Bash", ...over });
const bar = (name: RegExp | string) => screen.queryByRole("progressbar", { name });

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(Date.parse(START) + 30_000);
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("shows elapsed time against the timeout with a determinate bar", () => {
  render(<JobProgress detail={detail()} stats={stats()} />);
  expect(screen.getByText("30s")).toBeInTheDocument();
  expect(bar("Elapsed against timeout")).toHaveAttribute("aria-valuenow", "30");
  expect(bar("Elapsed against timeout")).toHaveAttribute("aria-valuetext", "30s of 1m 40s");
});

it("clamps the timeout bar at 100", () => {
  vi.setSystemTime(Date.parse(START) + 500_000);
  render(<JobProgress detail={detail()} stats={stats()} />);
  expect(bar("Elapsed against timeout")).toHaveAttribute("aria-valuenow", "100");
});

it.each([0, null, undefined])("shows elapsed only when timeout_s is %s", (timeout_s) => {
  render(<JobProgress detail={detail({ timeout_s })} stats={stats()} />);
  expect(screen.getByText("30s")).toBeInTheDocument();
  expect(bar("Elapsed against timeout")).toBeNull();
});

it("formats longer elapsed times", () => {
  vi.setSystemTime(Date.parse(START) + 65_000);
  const { unmount } = render(<JobProgress detail={detail()} stats={stats()} />);
  expect(screen.getByText("1m 05s")).toBeInTheDocument();
  unmount();
  vi.setSystemTime(Date.parse(START) + 3_720_000);
  render(<JobProgress detail={detail()} stats={stats()} />);
  expect(screen.getByText("1h 02m")).toBeInTheDocument();
});

it("hides elapsed when the job has not started", () => {
  render(<JobProgress detail={detail({ state: "queued", started_at: null })} stats={stats()} />);
  expect(screen.queryByText(/Elapsed/)).toBeNull();
  expect(bar("Elapsed against timeout")).toBeNull();
});

it("shows the context bar only for a positive window and clamps the percentage", () => {
  const { rerender } = render(<JobProgress detail={detail()} stats={stats({ telemetry: telemetry({ context_used: 25, context_window: 100 }) })} />);
  expect(bar("Context window")).toHaveAttribute("aria-valuenow", "25");
  expect(bar("Context window")).toHaveAttribute("aria-valuetext", "25% of context used");
  rerender(<JobProgress detail={detail()} stats={stats({ telemetry: telemetry({ context_used: 250, context_window: 100 }) })} />);
  expect(bar("Context window")).toHaveAttribute("aria-valuenow", "100");
  rerender(<JobProgress detail={detail()} stats={stats({ telemetry: telemetry({ context_used: -5, context_window: 100 }) })} />);
  expect(bar("Context window")).toHaveAttribute("aria-valuenow", "0");
  for (const t of [telemetry({ context_used: 5, context_window: 0 }), telemetry({ context_used: 5 }), telemetry({ context_window: 100 })]) {
    rerender(<JobProgress detail={detail()} stats={stats({ telemetry: t })} />);
    expect(bar("Context window")).toBeNull();
  }
});

it("shows only the reported token counts", () => {
  render(<JobProgress detail={detail()} stats={stats({ telemetry: telemetry({ input: 12_345, output: 0, cache_read: 7 }) })} />);
  expect(screen.getByText("Input")).toBeInTheDocument();
  expect(screen.getByText("12,345")).toBeInTheDocument();
  expect(screen.getByText("Output")).toBeInTheDocument();
  expect(screen.getByText("Cache read")).toBeInTheDocument();
  expect(screen.queryByText("Cache write")).toBeNull();
});

it("shows cost as USD, preferring the total over attempts, and hides it when absent", () => {
  const { rerender } = render(<JobProgress detail={detail()} stats={stats({ costUsd: 0.5, totalCostUsd: 1.2345 })} />);
  expect(screen.getByText("$1.2345")).toBeInTheDocument();
  rerender(<JobProgress detail={detail()} stats={stats({ costUsd: 0.5 })} />);
  expect(screen.getByText("$0.50")).toBeInTheDocument();
  rerender(<JobProgress detail={detail()} stats={stats()} />);
  expect(screen.queryByText("Cost")).toBeNull();
  expect(screen.queryByText(/NaN|\$/)).toBeNull();
});

it("shows tool count, turns, attempt, and targets separately", () => {
  render(<JobProgress detail={detail({ target_count: 2 })} stats={stats({ toolCount: 4, turnCount: 3, attempt: 3 })} />);
  expect(screen.getByText("Tools").nextSibling).toHaveTextContent("4");
  expect(screen.getByText("Turns").nextSibling).toHaveTextContent("3");
  expect(screen.getByText("Attempt").nextSibling).toHaveTextContent("3");
  expect(screen.getByText("Targets").nextSibling).toHaveTextContent("2");
  expect(screen.queryByText(/of 2/)).toBeNull();
});

it("hides attempt and targets when absent", () => {
  render(<JobProgress detail={detail()} stats={stats({ turnCount: 9, attempt: null })} />);
  expect(screen.getByText("Turns").nextSibling).toHaveTextContent("9");
  expect(screen.queryByText("Attempt")).toBeNull();
  expect(screen.queryByText("Targets")).toBeNull();
});

it("shows effective_reasoning in the stats list and defaults empty or missing values to default", () => {
  const { rerender } = render(<JobProgress detail={detail({ effective_reasoning: "high" })} stats={stats()} />);
  expect(screen.getByText("Reasoning").nextSibling).toHaveTextContent("high");

  for (const empty of ["", null, undefined]) {
    rerender(<JobProgress detail={detail({ effective_reasoning: empty })} stats={stats()} />);
    expect(screen.getByText("Reasoning").nextSibling).toHaveTextContent("default");
  }

  rerender(<JobProgress detail={detail({ effective_reasoning: "medium" })} stats={null} />);
  expect(screen.getByText("Reasoning").nextSibling).toHaveTextContent("medium");
});

it("shows a shimmer and the current step while running", () => {
  const { container, rerender } = render(<JobProgress detail={detail()} stats={stats({ currentStep: step({ text: "Bash", input: { command: "pnpm test\nsecond line" } }) })} />);
  expect(screen.getByText("Running Bash: pnpm test")).toBeInTheDocument();
  expect(container.querySelector("[data-shimmer]")).not.toBeNull();
  expect(bar("Execution progress")).not.toHaveAttribute("aria-valuenow");
  rerender(<JobProgress detail={detail()} stats={stats({ currentStep: step({ text: "Bash", input: { command: "x".repeat(200) } }) })} />);
  expect(screen.getByText(/^Running Bash: x+…$/).textContent?.length).toBeLessThan(110);
  rerender(<JobProgress detail={detail()} stats={stats({ currentStep: step({ text: "Read" }) })} />);
  expect(screen.getByText("Running Read")).toBeInTheDocument();
  rerender(<JobProgress detail={detail()} stats={stats({ currentStep: step({ kind: "thinking", text: "hmm" }) })} />);
  expect(screen.getByText("Thinking")).toBeInTheDocument();
  rerender(<JobProgress detail={detail()} stats={stats({ currentStep: step({ kind: "assistant", text: "hi" }) })} />);
  expect(screen.getByText("Responding")).toBeInTheDocument();
});

it("shows final values without a shimmer once the job is terminal", () => {
  const { container } = render(<JobProgress detail={detail({ state: "succeeded", finished_at: at(75) })} stats={stats({ toolCount: 2, currentStep: step({ text: "Bash" }) })} />);
  expect(screen.getByText("1m 15s")).toBeInTheDocument();
  expect(container.querySelector("[data-shimmer]")).toBeNull();
  expect(bar("Execution progress")).toBeNull();
  expect(screen.queryByText(/Running/)).toBeNull();
});

it("renders without stats", () => {
  render(<JobProgress detail={detail()} stats={null} />);
  expect(screen.getByText("30s")).toBeInTheDocument();
  expect(screen.queryByText("Tools")).toBeNull();
});

const ticks = () => vi.getTimerCount();

it("ticks the clock once per second", () => {
  render(<JobProgress detail={detail()} stats={stats()} />);
  act(() => vi.advanceTimersByTime(1000));
  expect(screen.getByText("31s")).toBeInTheDocument();
  act(() => vi.advanceTimersByTime(4000));
  expect(screen.getByText("35s")).toBeInTheDocument();
});

it("starts no interval for a terminal job and stops it when the job becomes terminal", () => {
  const { rerender } = render(<JobProgress detail={detail({ state: "succeeded", finished_at: at(50) })} stats={stats()} />);
  expect(ticks()).toBe(0);
  rerender(<JobProgress detail={detail()} stats={stats()} />);
  expect(ticks()).toBe(1);
  rerender(<JobProgress detail={detail({ state: "failed", finished_at: at(40) })} stats={stats()} />);
  expect(ticks()).toBe(0);
  expect(screen.getByText("40s")).toBeInTheDocument();
});

it("leaks no interval after unmount", () => {
  const { unmount } = render(<JobProgress detail={detail()} stats={stats()} />);
  expect(ticks()).toBe(1);
  unmount();
  expect(ticks()).toBe(0);
});

it("restarts one interval on a job switch without leaking the old one", () => {
  const { rerender } = render(<JobProgress detail={detail()} stats={stats()} />);
  rerender(<JobProgress detail={detail({ started_at: at(10) })} stats={stats()} />);
  expect(ticks()).toBe(1);
  expect(screen.getByText("20s")).toBeInTheDocument();
});

it("pauses while the document is hidden and catches up when visible", () => {
  const visibility = vi.spyOn(document, "visibilityState", "get");
  render(<JobProgress detail={detail()} stats={stats()} />);
  expect(ticks()).toBe(1);
  visibility.mockReturnValue("hidden");
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(ticks()).toBe(0);
  act(() => vi.advanceTimersByTime(10_000));
  expect(screen.getByText("30s")).toBeInTheDocument();
  visibility.mockReturnValue("visible");
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(ticks()).toBe(1);
  expect(screen.getByText("40s")).toBeInTheDocument();
});

it("starts no interval when the document is already hidden", () => {
  vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  render(<JobProgress detail={detail()} stats={stats()} />);
  expect(ticks()).toBe(0);
});

it("clamps elapsed to 0s when now is before started_at", () => {
  vi.setSystemTime(Date.parse(START) - 5000);
  render(<JobProgress detail={detail()} stats={stats()} />);
  expect(screen.getByText("0s")).toBeInTheDocument();
});

it("hides elapsed for a terminal job without finished_at", () => {
  render(<JobProgress detail={detail({ state: "failed", finished_at: null })} stats={stats()} />);
  expect(screen.queryByText(/Elapsed/)).toBeNull();
});

it("hides elapsed for an invalid started_at", () => {
  render(<JobProgress detail={detail({ started_at: "not a date" })} stats={stats()} />);
  expect(screen.queryByText(/Elapsed/)).toBeNull();
  expect(screen.queryByText(/NaN/)).toBeNull();
});

it("shows a tiny cost as below one hundredth of a cent and a real zero as $0.00", () => {
  const { rerender } = render(<JobProgress detail={detail()} stats={stats({ totalCostUsd: 0.00001 })} />);
  expect(screen.getByText("<$0.0001")).toBeInTheDocument();
  rerender(<JobProgress detail={detail()} stats={stats({ totalCostUsd: 0 })} />);
  expect(screen.getByText("$0.00")).toBeInTheDocument();
});

it("shows no shimmer or step label for a queued job that has a started_at", () => {
  const { container } = render(<JobProgress detail={detail({ state: "queued" })} stats={stats({ currentStep: step({ text: "Bash" }) })} />);
  expect(container.querySelector("[data-shimmer]")).toBeNull();
  expect(screen.queryByText(/Running/)).toBeNull();
});

it("does not mark the step label as a live region", () => {
  render(<JobProgress detail={detail()} stats={stats({ currentStep: step({ text: "Bash" }) })} />);
  expect(screen.queryByRole("status")).toBeNull();
});

it("renders nothing when no part has content", () => {
  const { container } = render(<JobProgress detail={detail({ state: "queued", started_at: null })} stats={null} />);
  expect(container).toBeEmptyDOMElement();
});

it("floors the context percentage", () => {
  render(<JobProgress detail={detail()} stats={stats({ telemetry: telemetry({ context_used: 999, context_window: 1000 }) })} />);
  expect(bar("Context window")).toHaveAttribute("aria-valuenow", "99");
  expect(screen.getByText("Context 99%")).toBeInTheDocument();
});
