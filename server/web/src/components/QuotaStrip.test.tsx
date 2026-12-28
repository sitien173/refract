import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Quotas } from "../api";
import { headerWindow, QuotaStrip, quotaIndicatorClass } from "./QuotaStrip";

const NOW = Date.parse("2026-12-08T10:00:00Z");

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("shows the 5h window as percent used in the strip and lists every window and reset time in the tooltip", async () => {
  const quotas: Quotas = {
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
    ],
  };

  render(<QuotaStrip quotas={quotas} now={NOW} />);

  const strip = screen.getByRole("region", { name: "Quota summary" });
  const bar = within(strip).getByRole("progressbar", { name: "Claude quota" });
  expect(bar).toHaveAttribute("aria-valuenow", "22");
  expect(bar).toHaveAttribute("aria-valuetext", "5h 22% used");
  expect(within(strip).getByText("5h 22% used")).toBeInTheDocument();

  const trigger = within(strip).getByRole("button", { name: /Claude/ });
  fireEvent.focus(trigger);

  const tooltip = await screen.findByRole("tooltip");
  expect(tooltip).toHaveTextContent("5h");
  expect(tooltip).toHaveTextContent("22% used");
  expect(tooltip).toHaveTextContent("in 2h 10m");
  expect(tooltip).toHaveTextContent("weekly");
  expect(tooltip).toHaveTextContent("68% used");
  expect(tooltip).toHaveTextContent("in 3d 4h");
});

it("picks the most used 5h window, and falls back to the peak window without a 5h window", () => {
  expect(
    headerWindow([
      { id: "gemini-weekly", label: "Gemini Models weekly", used_percent: 90, window_minutes: 10080, resets_at: null },
      { id: "gemini-5h", label: "Gemini Models 5h", used_percent: 7, window_minutes: 300, resets_at: null },
      { id: "3p-5h", label: "Claude and GPT models 5h", used_percent: 12, window_minutes: 300, resets_at: null },
    ])?.id,
  ).toBe("3p-5h");
  expect(
    headerWindow([
      { id: "daily", label: "daily", used_percent: 30, window_minutes: 1440, resets_at: null },
      { id: "weekly", label: "weekly", used_percent: 60, window_minutes: 10080, resets_at: null },
    ])?.id,
  ).toBe("weekly");
  expect(headerWindow([])).toBeNull();
});

it("keeps warning colors tied to used_percent thresholds", () => {
  expect(quotaIndicatorClass(20, false)).toBe("bg-primary");
  expect(quotaIndicatorClass(75, false)).toBe("bg-warning-foreground");
  expect(quotaIndicatorClass(90, false)).toBe("bg-destructive");
  expect(quotaIndicatorClass(95, true)).toBe("bg-muted-foreground");
});

it("marks stale readings visually and shows fetched_at and the failure hint in the tooltip", async () => {
  const quotas: Quotas = {
    probing: true,
    providers: [
      {
        id: "codex",
        label: "Codex",
        status: "error",
        stale: true,
        fetched_at: "2026-12-08T09:45:00+00:00",
        hint: "HTTP 429",
        windows: [{ id: "primary", label: "5h", used_percent: 45, window_minutes: 300, resets_at: "2026-12-08T11:30:00+00:00" }],
      },
    ],
  };

  render(<QuotaStrip quotas={quotas} now={NOW} />);

  const strip = screen.getByRole("region", { name: "Quota summary" });
  const trigger = within(strip).getByRole("button", { name: /Codex/ });
  expect(trigger).toHaveAttribute("data-stale", "true");
  expect(within(trigger).getByText("Stale")).toBeInTheDocument();
  expect(within(trigger).getByText("5h 45% used")).toBeInTheDocument();

  const bar = within(trigger).getByRole("progressbar", { name: "Codex quota" });
  expect(bar).toHaveAttribute("aria-valuenow", "45");
  expect(bar).toHaveAttribute("aria-valuetext", "5h 45% used (stale)");

  fireEvent.focus(trigger);

  const tooltip = await screen.findByRole("tooltip");
  expect(tooltip).toHaveTextContent("Stale");
  expect(tooltip).toHaveTextContent("HTTP 429");
  expect(tooltip).toHaveTextContent("2026-12-08T09:45:00+00:00");
  expect(tooltip).toHaveTextContent("5h");
  expect(tooltip).toHaveTextContent("45% used");
});

it("renders error, disabled, and ok-without-windows providers with their hints", async () => {
  const quotas: Quotas = {
    probing: true,
    providers: [
      {
        id: "claude",
        label: "Claude",
        status: "disabled",
        stale: false,
        fetched_at: null,
        hint: "Quota probes are off",
        windows: [],
      },
      {
        id: "codex",
        label: "Codex",
        status: "error",
        stale: false,
        fetched_at: null,
        hint: "timeout",
        windows: [],
      },
      {
        id: "antigravity",
        label: "Antigravity",
        status: "ok",
        stale: false,
        fetched_at: "2026-12-08T10:00:00+00:00",
        hint: null,
        windows: [],
      },
    ],
  };

  render(<QuotaStrip quotas={quotas} now={NOW} />);

  const strip = screen.getByRole("region", { name: "Quota summary" });
  expect(within(strip).queryByRole("progressbar")).not.toBeInTheDocument();

  const claudeTrigger = within(strip).getByRole("button", { name: /Claude/ });
  expect(claudeTrigger).toHaveTextContent("Disabled");
  fireEvent.focus(claudeTrigger);
  expect(await screen.findByRole("tooltip")).toHaveTextContent("Quota probes are off");
  fireEvent.blur(claudeTrigger);

  const codexTrigger = within(strip).getByRole("button", { name: /Codex/ });
  expect(codexTrigger).toHaveTextContent("Error");
  fireEvent.focus(codexTrigger);
  expect(await screen.findByRole("tooltip")).toHaveTextContent("timeout");
  fireEvent.blur(codexTrigger);

  const agyTrigger = within(strip).getByRole("button", { name: /Antigravity/ });
  expect(agyTrigger).toHaveTextContent("No data");
  fireEvent.focus(agyTrigger);
  expect(await screen.findByRole("tooltip")).toHaveTextContent("No quota windows reported");
});

it("shows loading and query-error states when no quota data is loaded", () => {
  const { rerender } = render(<QuotaStrip quotas={null} loading now={NOW} />);
  expect(screen.getByRole("region", { name: "Quota summary" })).toHaveTextContent("Loading quotas");

  rerender(<QuotaStrip quotas={null} error="Server offline" now={NOW} />);
  expect(screen.getByRole("region", { name: "Quota summary" })).toHaveTextContent("Quotas unavailable");
});

it("shows each phone provider as plain text with no link", () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  const quotas: Quotas = {
    probing: false,
    providers: [
      {
        id: "claude",
        label: "Claude",
        status: "ok",
        stale: false,
        fetched_at: null,
        hint: null,
        windows: [{ id: "five_hour", label: "5h", used_percent: 22, window_minutes: 300, resets_at: null }],
      },
    ],
  };
  render(<QuotaStrip quotas={quotas} now={NOW} />);

  const strip = screen.getByRole("region", { name: "Quota summary" });
  expect(within(strip).queryByRole("link")).not.toBeInTheDocument();
  expect(strip).toHaveTextContent("Claude");
  expect(strip).toHaveTextContent("5h 22% used");
});

it("stacks the providers as full-width rows in the sidebar", () => {
  const quotas: Quotas = {
    probing: false,
    providers: ["claude", "codex"].map((id) => ({ id, label: id, status: "ok", stale: false, fetched_at: null, hint: null, windows: [] })),
  };
  render(<QuotaStrip quotas={quotas} now={NOW} />);

  const strip = screen.getByRole("region", { name: "Quota summary" });
  expect(strip).toHaveClass("lg:flex-col", "lg:items-stretch");
  for (const trigger of within(strip).getAllByRole("button")) expect(trigger).toHaveClass("lg:w-full");
});
