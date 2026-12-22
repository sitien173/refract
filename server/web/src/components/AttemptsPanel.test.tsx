import { render, screen, within } from "@testing-library/react";
import { expect, it } from "vitest";
import type { Attempt } from "../api";
import { AttemptsPanel } from "./AttemptsPanel";

const START_TIME_FORMAT: Intl.DateTimeFormatOptions = {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
};

const expectedStartTime = (iso: string) => new Date(iso).toLocaleString(undefined, START_TIME_FORMAT);

const makeAttempt = (overrides: Partial<Attempt> = {}): Attempt => ({
  seq: 1,
  reason: "initial",
  target: "primary",
  backend: "claude",
  model: "claude-sonnet",
  reasoning: "high",
  state: "succeeded",
  failure_kind: null,
  started_at: "2026-11-08T10:00:00Z",
  finished_at: "2026-11-08T10:00:12Z",
  duration_ms: 12345,
  replay_safe: true,
  tokens: {
    context_used: 4000,
    context_window: 200000,
    input: 12500,
    output: 3450,
    cache_read: 9876,
    cache_write: 1024,
  },
  ...overrides,
});

it("renders No attempts recorded for empty, null, and undefined attempts without crashing", () => {
  const { rerender } = render(<AttemptsPanel attempts={[]} />);
  expect(screen.getByText("No attempts recorded.")).toBeInTheDocument();
  expect(screen.queryByRole("list")).not.toBeInTheDocument();
  expect(screen.queryByRole("table")).not.toBeInTheDocument();

  rerender(<AttemptsPanel attempts={null} />);
  expect(screen.getByText("No attempts recorded.")).toBeInTheDocument();

  rerender(<AttemptsPanel attempts={undefined} />);
  expect(screen.getByText("No attempts recorded.")).toBeInTheDocument();
});

it("renders one attempt with a single chain item, no arrows, and all table columns with locale formatting and tabular-nums", () => {
  const { container } = render(<AttemptsPanel attempts={[makeAttempt()]} />);

  const chain = screen.getByRole("list", { name: "Failover chain" });
  expect(chain.tagName).toBe("OL");
  const items = within(chain).getAllByRole("listitem");
  expect(items).toHaveLength(1);
  expect(items[0]).toHaveTextContent("initial: primary");
  expect(chain.querySelectorAll('[aria-hidden="true"]')).toHaveLength(0);

  const table = screen.getByRole("table", { name: "Job attempts" });
  const headers = within(table)
    .getAllByRole("columnheader")
    .map((th) => th.textContent);
  expect(headers).toEqual([
    "Seq",
    "Reason",
    "Target",
    "Backend",
    "Model",
    "Reasoning",
    "State",
    "Failure kind",
    "Start time",
    "Duration",
    "Input",
    "Output",
    "Cache read",
    "Cache write",
    "Replay safe",
  ]);

  const rows = within(table).getAllByRole("row");
  expect(rows).toHaveLength(2);
  const cells = within(rows[1]).getAllByRole("cell");
  expect(cells.map((cell) => cell.textContent)).toEqual([
    "1",
    "initial",
    "primary",
    "claude",
    "claude-sonnet",
    "high",
    "succeeded",
    "-",
    expectedStartTime("2026-11-08T10:00:00Z"),
    `${(12.345).toLocaleString(undefined, { minimumFractionDigits: 1, maximumFractionDigits: 1 })} s`,
    (12500).toLocaleString(),
    (3450).toLocaleString(),
    (9876).toLocaleString(),
    (1024).toLocaleString(),
    "Yes",
  ]);

  // Start time uses a <time dateTime> element with full ISO in title and compact local text.
  const startTimeEl = cells[8].querySelector("time");
  expect(startTimeEl).not.toBeNull();
  expect(startTimeEl).toHaveAttribute("datetime", "2026-11-08T10:00:00Z");
  expect(startTimeEl).toHaveAttribute("title", "2026-11-08T10:00:00Z");
  expect(startTimeEl).toHaveTextContent(expectedStartTime("2026-11-08T10:00:00Z"));
  expect(table).toHaveClass("text-xs");
  expect(cells[8]).toHaveClass("px-1.5", "py-2");

  // Duration and token columns use tabular-nums.
  for (const index of [0, 8, 9, 10, 11, 12, 13]) {
    expect(cells[index]).toHaveClass("tabular-nums");
  }
  expect(container.textContent).not.toContain("NaN");
});

it("renders a failover chain with screen-reader-skipped arrows and multiple attempt rows", () => {
  const attempts = [
    makeAttempt({
      seq: 1,
      reason: "initial",
      target: "target-a",
      backend: "claude",
      model: "claude-sonnet",
      state: "failed",
      failure_kind: "rate_limit",
      duration_ms: 450,
      replay_safe: true,
    }),
    makeAttempt({
      seq: 2,
      reason: "retry",
      target: "target-a",
      backend: "claude",
      model: "claude-sonnet",
      state: "failed",
      failure_kind: "timeout",
      duration_ms: 1234500,
      replay_safe: true,
    }),
    makeAttempt({
      seq: 3,
      reason: "fallback",
      target: "target-b",
      backend: "codex",
      model: "gpt-5",
      state: "succeeded",
      failure_kind: null,
      duration_ms: 2500,
      replay_safe: false,
    }),
  ];

  render(<AttemptsPanel attempts={attempts} />);

  const chain = screen.getByRole("list", { name: "Failover chain" });
  const items = within(chain).getAllByRole("listitem");
  expect(items).toHaveLength(3);
  expect(items[0]).toHaveTextContent("initial: target-a");
  expect(items[1]).toHaveTextContent("retry: target-a");
  expect(items[2]).toHaveTextContent("fallback: target-b");

  const arrows = chain.querySelectorAll('[aria-hidden="true"]');
  expect(arrows).toHaveLength(2);
  for (const arrow of arrows) {
    expect(arrow).toHaveAttribute("aria-hidden", "true");
  }

  const rows = within(screen.getByRole("table", { name: "Job attempts" })).getAllByRole("row");
  expect(rows).toHaveLength(4);
  expect(within(rows[1]).getAllByRole("cell")[7]).toHaveTextContent("rate_limit");
  expect(within(rows[1]).getAllByRole("cell")[9]).toHaveTextContent("450 ms");
  expect(within(rows[2]).getAllByRole("cell")[7]).toHaveTextContent("timeout");
  expect(within(rows[2]).getAllByRole("cell")[9]).toHaveTextContent(`${(1234.5).toLocaleString(undefined, { minimumFractionDigits: 1, maximumFractionDigits: 1 })} s`);
  expect(within(rows[3]).getAllByRole("cell")[14]).toHaveTextContent("No");
});

it("handles null tokens, null token fields, null model, empty backend, empty reasoning, and null duration safely", () => {
  const attempts = [
    makeAttempt({
      seq: 1,
      backend: "",
      model: null,
      reasoning: "",
      state: "running",
      failure_kind: null,
      finished_at: null,
      duration_ms: null,
      replay_safe: false,
      tokens: {
        context_used: null,
        context_window: null,
        input: null,
        output: null,
        cache_read: null,
        cache_write: null,
      },
    }),
    makeAttempt({
      seq: 2,
      reason: "fallback",
      target: "secondary",
      backend: "codex",
      model: null,
      reasoning: null,
      state: "failed",
      failure_kind: "execution_error",
      duration_ms: 0,
      replay_safe: false,
      tokens: null,
    }),
  ];

  render(<AttemptsPanel attempts={attempts} />);
  const rows = within(screen.getByRole("table", { name: "Job attempts" })).getAllByRole("row");

  const row1 = within(rows[1])
    .getAllByRole("cell")
    .map((cell) => cell.textContent);
  expect(row1).toEqual(["1", "initial", "primary", "-", "-", "default", "running", "-", expectedStartTime("2026-11-08T10:00:00Z"), "-", "-", "-", "-", "-", "No"]);

  const row2 = within(rows[2])
    .getAllByRole("cell")
    .map((cell) => cell.textContent);
  expect(row2).toEqual([
    "2",
    "fallback",
    "secondary",
    "codex",
    "-",
    "default",
    "failed",
    "execution_error",
    expectedStartTime("2026-11-08T10:00:00Z"),
    "0 ms",
    "-",
    "-",
    "-",
    "-",
    "No",
  ]);
});

it("falls back to raw start time text inside <time> when started_at is not a parseable date", () => {
  render(<AttemptsPanel attempts={[makeAttempt({ started_at: "unknown-time" })]} />);
  const rows = within(screen.getByRole("table", { name: "Job attempts" })).getAllByRole("row");
  const startTimeEl = within(rows[1]).getAllByRole("cell")[8].querySelector("time");
  expect(startTimeEl).toHaveAttribute("datetime", "unknown-time");
  expect(startTimeEl).toHaveAttribute("title", "unknown-time");
  expect(startTimeEl).toHaveTextContent("unknown-time");
});

it("shows each attempt's worker session in short form with the full ID on hover, and nothing for an attempt without one", () => {
  const attempts = [
    makeAttempt({ seq: 1, backend_session_id: "7b1e0d44-5c3a-4f1e-9d2b-0123456789ab" }),
    makeAttempt({ seq: 2, reason: "retry", backend_session_id: "9c0ffee1-0000-4000-8000-000000000000" }),
    makeAttempt({ seq: 3, reason: "fallback", backend_session_id: null }),
  ];
  render(<AttemptsPanel attempts={attempts} />);
  const table = screen.getByRole("table", { name: "Job attempts" });
  const headers = within(table)
    .getAllByRole("columnheader")
    .map((th) => th.textContent);
  expect(headers.slice(0, 6)).toEqual(["Seq", "Reason", "Target", "Backend", "Session", "Model"]);
  const rows = within(table).getAllByRole("row");
  const session = (row: number) => within(rows[row]).getAllByRole("cell")[4];
  expect(session(1)).toHaveTextContent("7b1e0d44…");
  expect(within(session(1)).getByText("7b1e0d44…")).toHaveAttribute("title", "7b1e0d44-5c3a-4f1e-9d2b-0123456789ab");
  expect(session(2)).toHaveTextContent("9c0ffee1…");
  expect(session(3)).toBeEmptyDOMElement();
});

it("has no Session column when no attempt recorded a worker session", () => {
  render(<AttemptsPanel attempts={[makeAttempt({ backend_session_id: null }), makeAttempt({ seq: 2 })]} />);
  expect(within(screen.getByRole("table", { name: "Job attempts" })).queryByRole("columnheader", { name: "Session" })).toBeNull();
});
