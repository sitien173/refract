import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import type { Quotas } from "../api";
import { QuotaStrip } from "./QuotaStrip";

const NOW = Date.parse("2026-12-08T10:00:00Z");

afterEach(() => {
  cleanup();
});

it("renders the peak bar with text percent and lists every window and reset time in the tooltip", async () => {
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
  expect(bar).toHaveAttribute("aria-valuenow", "68");
  expect(bar).toHaveAttribute("aria-valuetext", "68% used");
  expect(within(strip).getByText("68%")).toBeInTheDocument();

  const trigger = within(strip).getByRole("button", { name: /Claude/ });
  fireEvent.focus(trigger);

  const tooltip = await screen.findByRole("tooltip");
  expect(tooltip).toHaveTextContent("5h");
  expect(tooltip).toHaveTextContent("22%");
  expect(tooltip).toHaveTextContent("in 2h 10m");
  expect(tooltip).toHaveTextContent("weekly");
  expect(tooltip).toHaveTextContent("68%");
  expect(tooltip).toHaveTextContent("in 3d 4h");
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
  expect(within(trigger).getByText("45%")).toBeInTheDocument();

  const bar = within(trigger).getByRole("progressbar", { name: "Codex quota" });
  expect(bar).toHaveAttribute("aria-valuetext", "45% used (stale)");

  fireEvent.focus(trigger);

  const tooltip = await screen.findByRole("tooltip");
  expect(tooltip).toHaveTextContent("Stale");
  expect(tooltip).toHaveTextContent("HTTP 429");
  expect(tooltip).toHaveTextContent("2026-12-08T09:45:00+00:00");
  expect(tooltip).toHaveTextContent("5h");
  expect(tooltip).toHaveTextContent("45%");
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
