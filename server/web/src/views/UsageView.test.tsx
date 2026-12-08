import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Quotas, Stats } from "../api";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { UsageView } from "./UsageView";

const NOW = Date.parse("2026-12-08T10:00:00Z");

const choose = (option: HTMLElement) => {
  fireEvent.pointerDown(option);
  fireEvent.mouseDown(option);
  fireEvent.pointerUp(option);
  fireEvent.mouseUp(option);
  fireEvent.click(option);
};

const emptyStats = (days: number): Stats => ({
  days,
  work_delegated: {
    by_agent: {},
    by_state: {},
    breakdown: [],
    worker_hours: 0,
    success_rate: 0,
    daily: {},
  },
  failover_saves: {
    skipped_targets: 0,
    retries: 0,
    attempts_by_reason: {},
    unknown_skipped_targets: 0,
    unknown_attempts: 0,
  },
  tokens: {
    by_backend: {},
    by_model: {},
    by_target: {},
  },
});

const fullStats = (days: number): Stats => ({
  days,
  work_delegated: {
    by_agent: { implement: { succeeded: 12 } },
    by_state: { succeeded: 12 },
    breakdown: [{ profile: "default", agent: "implement", target: "cc/opus", state: "succeeded", jobs: 12 }],
    worker_hours: 1.5,
    success_rate: 1,
    daily: { "2026-12-08": { succeeded: 12, failed: 0 } },
  },
  failover_saves: {
    skipped_targets: 0,
    retries: 0,
    attempts_by_reason: { initial: 12 },
    unknown_skipped_targets: 0,
    unknown_attempts: 0,
  },
  tokens: {
    by_backend: {
      claude: { input: 1000, uncached_input: 700, output: 500, cache_read: 200, cache_write: 100, jobs: 10, cache_hit_ratio: 0.2222 },
      codex: { input: 400, uncached_input: 300, output: 150, cache_read: 100, cache_write: 0, jobs: 2, cache_hit_ratio: 0.25 },
    },
    by_model: {
      opus: { input: 1000, uncached_input: 700, output: 500, cache_read: 200, cache_write: 100, jobs: 10, cache_hit_ratio: 0.2222 },
      "gpt-5": { input: 400, uncached_input: 300, output: 150, cache_read: 100, cache_write: 0, jobs: 2, cache_hit_ratio: 0.25 },
    },
    by_target: {
      "cc/opus": { input: 1000, uncached_input: 700, output: 500, cache_read: 200, cache_write: 100, jobs: 10, cache_hit_ratio: 0.2222 },
      "codex/gpt-5": { input: 400, uncached_input: 300, output: 150, cache_read: 100, cache_write: 0, jobs: 2, cache_hit_ratio: 0.25 },
    },
  },
});

const fullQuotas: Quotas = {
  probing: true,
  providers: [
    {
      id: "claude",
      label: "Claude",
      status: "ok",
      stale: false,
      fetched_at: "2026-12-08T10:00:00+00:00",
      hint: null,
      windows: [
        { id: "five_hour", label: "5h", used_percent: 22, window_minutes: 300, resets_at: "2026-12-08T12:10:00+00:00" },
        { id: "seven_day", label: "weekly", used_percent: 68, window_minutes: 10080, resets_at: "2026-12-11T14:00:00+00:00" },
      ],
    },
    {
      id: "codex",
      label: "Codex",
      status: "no_login",
      stale: false,
      fetched_at: null,
      hint: "Run `codex` once",
      windows: [],
    },
    {
      id: "antigravity",
      label: "Antigravity",
      status: "unavailable",
      stale: false,
      fetched_at: null,
      hint: "Start Antigravity",
      windows: [],
    },
  ],
};

afterEach(() => {
  cleanup();
});

it("renders full quota cards, token totals, breakdown tabs, and switches day windows", async () => {
  const onDaysChange = vi.fn();
  const loadStats = vi.fn().mockImplementation((days: number) => Promise.resolve(fullStats(days)));
  const queryClient = createTestQueryClient();

  render(<UsageView days={7} onDaysChange={onDaysChange} quotas={fullQuotas} loadStats={loadStats} now={NOW} />, {
    wrapper: createQueryWrapper(queryClient),
  });

  const quotasRegion = screen.getByRole("region", { name: "Provider quotas" });
  const claudeCard = within(quotasRegion).getByRole("article", { name: "Claude quota" });
  expect(within(claudeCard).getByRole("progressbar", { name: "Claude 5h quota" })).toHaveAttribute("aria-valuenow", "22");
  expect(within(claudeCard).getByText("22%")).toBeInTheDocument();
  expect(within(claudeCard).getByText("in 2h 10m")).toBeInTheDocument();
  expect(within(claudeCard).getByRole("progressbar", { name: "Claude weekly quota" })).toHaveAttribute("aria-valuenow", "68");
  expect(within(claudeCard).getByText("68%")).toBeInTheDocument();

  const codexCard = within(quotasRegion).getByRole("article", { name: "Codex quota" });
  expect(codexCard).toHaveTextContent("No login");
  expect(codexCard).toHaveTextContent("Run `codex` once");

  const agyCard = within(quotasRegion).getByRole("article", { name: "Antigravity quota" });
  expect(agyCard).toHaveTextContent("Unavailable");
  expect(agyCard).toHaveTextContent("Start Antigravity");

  const tokenRegion = screen.getByRole("region", { name: "Token usage" });
  const backendTable = await within(tokenRegion).findByRole("table", { name: "Tokens by backend" });
  expect(backendTable).toHaveTextContent("claude");
  expect(backendTable).toHaveTextContent("codex");
  expect(within(backendTable).getByRole("progressbar", { name: "Cache hit ratio for claude" })).toHaveAttribute("aria-valuenow", "22");
  expect(backendTable).toHaveTextContent("22.2%");

  const totals = within(tokenRegion).getByLabelText("Token totals");
  expect(totals).toHaveTextContent("12");
  expect(totals).toHaveTextContent("1,000");
  expect(totals).toHaveTextContent("650");
  expect(totals).toHaveTextContent("300");

  fireEvent.click(within(tokenRegion).getByRole("tab", { name: "By model" }));
  const modelTable = within(tokenRegion).getByRole("table", { name: "Tokens by model" });
  expect(modelTable).toHaveTextContent("opus");
  expect(modelTable).toHaveTextContent("gpt-5");

  fireEvent.click(within(tokenRegion).getByRole("tab", { name: "By target" }));
  const targetTable = within(tokenRegion).getByRole("table", { name: "Tokens by target" });
  expect(targetTable).toHaveTextContent("cc/opus");
  expect(targetTable).toHaveTextContent("codex/gpt-5");

  const trigger = within(tokenRegion).getByRole("combobox", { name: "Time window" });
  expect(trigger).toHaveTextContent("7 days");
  fireEvent.click(trigger);
  await screen.findByRole("listbox");
  await act(() => new Promise((resolve) => setTimeout(resolve, 250)));
  choose(screen.getByRole("option", { name: "30 days" }));
  await waitFor(() => expect(onDaysChange).toHaveBeenCalledWith(30));
});

it("shows stale cards with fetched_at and handles ok providers with zero windows", async () => {
  const quotas: Quotas = {
    probing: true,
    providers: [
      {
        id: "claude",
        label: "Claude",
        status: "error",
        stale: true,
        fetched_at: "2026-12-08T09:30:00+00:00",
        hint: "HTTP 429",
        windows: [{ id: "five_hour", label: "5h", used_percent: 82, window_minutes: 300, resets_at: "2026-12-08T11:00:00+00:00" }],
      },
      {
        id: "codex",
        label: "Codex",
        status: "ok",
        stale: false,
        fetched_at: "2026-12-08T10:00:00+00:00",
        hint: null,
        windows: [],
      },
    ],
  };

  render(<UsageView days={7} onDaysChange={vi.fn()} quotas={quotas} loadStats={vi.fn().mockResolvedValue(emptyStats(7))} now={NOW} />, {
    wrapper: createQueryWrapper(createTestQueryClient()),
  });

  const claudeCard = screen.getByRole("article", { name: "Claude quota" });
  expect(claudeCard).toHaveAttribute("data-stale", "true");
  expect(claudeCard).toHaveTextContent("Stale");
  expect(claudeCard).toHaveTextContent("2026-12-08T09:30:00+00:00");
  expect(claudeCard).toHaveTextContent("HTTP 429");
  expect(within(claudeCard).getByRole("progressbar", { name: "Claude 5h quota" })).toHaveAttribute("aria-valuetext", "82% used (stale)");

  const codexCard = screen.getByRole("article", { name: "Codex quota" });
  expect(codexCard).toHaveTextContent("No quota windows reported");
});

it("shows empty states when no providers or token usage exist", async () => {
  render(<UsageView days={7} onDaysChange={vi.fn()} quotas={{ probing: true, providers: [] }} loadStats={vi.fn().mockResolvedValue(emptyStats(7))} now={NOW} />, {
    wrapper: createQueryWrapper(createTestQueryClient()),
  });

  expect(screen.getByText("No quota providers configured.")).toBeInTheDocument();
  expect(await screen.findByText("No token usage in this window.")).toBeInTheDocument();
  expect(screen.queryByRole("table")).not.toBeInTheDocument();
});

it("shows alerts when quotas or stats fail to load", async () => {
  const loadStats = vi.fn().mockRejectedValue(new Error("Stats unavailable"));

  render(<UsageView days={7} onDaysChange={vi.fn()} quotas={null} quotasError="Quotas endpoint failed" loadStats={loadStats} now={NOW} />, {
    wrapper: createQueryWrapper(createTestQueryClient()),
  });

  await waitFor(() => {
    const alerts = screen.getAllByRole("alert");
    expect(alerts.map((el) => el.textContent)).toEqual(["Quotas endpoint failed", "Stats unavailable"]);
  });
});
