import { render, screen, within } from "@testing-library/react";
import { expect, it } from "vitest";
import type { ProviderQuota } from "../api";
import { ProviderQuotaCard } from "./ProviderQuotaCard";

const NOW = Date.parse("2026-12-08T10:00:00Z");

const claude: ProviderQuota = {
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
};

it("renders percent used bars with reset times for an ok provider", () => {
  render(<ProviderQuotaCard provider={claude} now={NOW} />);

  const card = screen.getByRole("article", { name: "Claude quota" });
  expect(card).not.toHaveAttribute("data-stale");
  const fiveHourBar = within(card).getByRole("progressbar", { name: "Claude 5h quota" });
  expect(fiveHourBar).toHaveAttribute("aria-valuenow", "22");
  expect(fiveHourBar).toHaveAttribute("aria-valuetext", "22% used");
  expect(within(card).getByText("22% used")).toBeInTheDocument();
  expect(within(card).getByText("in 2h 10m")).toBeInTheDocument();
  const weeklyBar = within(card).getByRole("progressbar", { name: "Claude weekly quota" });
  expect(weeklyBar).toHaveAttribute("aria-valuenow", "68");
  expect(weeklyBar).toHaveAttribute("aria-valuetext", "68% used");
  expect(within(card).getByText("68% used")).toBeInTheDocument();
});

it("shows status badges and hints for no_login and unavailable providers", () => {
  const { rerender } = render(
    <ProviderQuotaCard provider={{ ...claude, id: "codex", label: "Codex", status: "no_login", fetched_at: null, hint: "Run `codex` once", windows: [] }} now={NOW} />,
  );
  const codexCard = screen.getByRole("article", { name: "Codex quota" });
  expect(codexCard).toHaveTextContent("No login");
  expect(codexCard).toHaveTextContent("Run `codex` once");

  rerender(
    <ProviderQuotaCard
      provider={{ ...claude, id: "antigravity", label: "Antigravity", status: "unavailable", fetched_at: null, hint: "agy usage timed out", windows: [] }}
      now={NOW}
    />,
  );
  const agyCard = screen.getByRole("article", { name: "Antigravity quota" });
  expect(agyCard).toHaveTextContent("Unavailable");
  expect(agyCard).toHaveTextContent("agy usage timed out");
});

it("shows a stale card with fetched_at and a stale bar value text", () => {
  render(
    <ProviderQuotaCard
      provider={{
        ...claude,
        status: "error",
        stale: true,
        fetched_at: "2026-12-08T09:30:00+00:00",
        hint: "HTTP 429",
        windows: [{ id: "five_hour", label: "5h", used_percent: 82, window_minutes: 300, resets_at: "2026-12-08T11:00:00+00:00" }],
      }}
      now={NOW}
    />,
  );

  const card = screen.getByRole("article", { name: "Claude quota" });
  expect(card).toHaveAttribute("data-stale", "true");
  expect(card).toHaveTextContent("Stale");
  expect(card).toHaveTextContent("2026-12-08T09:30:00+00:00");
  expect(card).toHaveTextContent("HTTP 429");
  const bar = within(card).getByRole("progressbar", { name: "Claude 5h quota" });
  expect(bar).toHaveAttribute("aria-valuenow", "82");
  expect(bar).toHaveAttribute("aria-valuetext", "82% used (stale)");
  expect(within(card).getByText("82% used")).toBeInTheDocument();
});

it("handles an ok provider with zero windows", () => {
  render(<ProviderQuotaCard provider={{ ...claude, id: "codex", label: "Codex", windows: [] }} now={NOW} />);
  expect(screen.getByRole("article", { name: "Codex quota" })).toHaveTextContent("No quota windows reported");
});
