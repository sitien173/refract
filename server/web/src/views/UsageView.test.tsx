import { cleanup, createEvent, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Quotas } from "../api";
import { UsageView } from "./UsageView";

const NOW = Date.parse("2026-12-08T10:00:00Z");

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

it("renders quota cards without token tables or a day selector and links to Insights in-app", () => {
  const onNavigate = vi.fn();
  let parentSawDefaultPrevented: boolean | null = null;

  render(
    // biome-ignore lint/a11y/noStaticElementInteractions: test wrapper observes click bubbling after UsageView handles the Insights link click
    // biome-ignore lint/a11y/useKeyWithClickEvents: test wrapper observes click bubbling after UsageView handles the Insights link click
    <div
      onClick={(event) => {
        parentSawDefaultPrevented = event.defaultPrevented;
        event.preventDefault();
      }}
    >
      <UsageView quotas={fullQuotas} onNavigate={onNavigate} now={NOW} />
    </div>,
  );

  expect(screen.getByRole("heading", { level: 1, name: "Usage" })).toBeInTheDocument();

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

  expect(screen.queryByRole("region", { name: "Token usage" })).not.toBeInTheDocument();
  expect(screen.queryByRole("table")).not.toBeInTheDocument();
  expect(screen.queryByRole("combobox", { name: "Time window" })).not.toBeInTheDocument();

  const insightsLink = screen.getByRole("link", { name: "Insights" });
  expect(insightsLink).toHaveAttribute("href", "/dashboard/insights");
  expect(insightsLink.closest("p")).toHaveTextContent("Token usage by model, backend, and target is on Insights.");

  fireEvent(insightsLink, createEvent.click(insightsLink, { button: 0 }));
  expect(parentSawDefaultPrevented).toBe(true);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/insights");

  onNavigate.mockClear();
  parentSawDefaultPrevented = null;
  fireEvent(insightsLink, createEvent.click(insightsLink, { button: 0, ctrlKey: true }));
  expect(parentSawDefaultPrevented).toBe(false);
  expect(onNavigate).not.toHaveBeenCalled();
});

it("shows stale cards with fetched_at and handles ok providers with zero windows", () => {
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

  render(<UsageView quotas={quotas} onNavigate={vi.fn()} now={NOW} />);

  const claudeCard = screen.getByRole("article", { name: "Claude quota" });
  expect(claudeCard).toHaveAttribute("data-stale", "true");
  expect(claudeCard).toHaveTextContent("Stale");
  expect(claudeCard).toHaveTextContent("2026-12-08T09:30:00+00:00");
  expect(claudeCard).toHaveTextContent("HTTP 429");
  expect(within(claudeCard).getByRole("progressbar", { name: "Claude 5h quota" })).toHaveAttribute("aria-valuetext", "82% used (stale)");

  const codexCard = screen.getByRole("article", { name: "Codex quota" });
  expect(codexCard).toHaveTextContent("No quota windows reported");
});

it("shows empty state when no quota providers are configured", () => {
  render(<UsageView quotas={{ probing: true, providers: [] }} onNavigate={vi.fn()} now={NOW} />);

  expect(screen.getByText("No quota providers configured.")).toBeInTheDocument();
  expect(screen.queryByRole("article")).not.toBeInTheDocument();
});

it("shows loading, initial error alerts, and refresh warnings for quotas", () => {
  const { rerender } = render(<UsageView quotas={null} quotasLoading onNavigate={vi.fn()} now={NOW} />);
  expect(screen.getByRole("status")).toHaveTextContent("Loading quotas");

  rerender(<UsageView quotas={null} quotasError="Quotas endpoint failed" onNavigate={vi.fn()} now={NOW} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Quotas endpoint failed");

  rerender(<UsageView quotas={fullQuotas} quotasError="Temporary outage" onNavigate={vi.fn()} now={NOW} />);
  expect(screen.getByRole("status")).toHaveTextContent("Showing last loaded quotas. Refreshing failed: Temporary outage");
  expect(screen.getByRole("article", { name: "Claude quota" })).toBeInTheDocument();
});
