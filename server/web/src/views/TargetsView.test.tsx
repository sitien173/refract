import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TargetsView } from "./TargetsView";

const target = {
  id: "local",
  model: "model-x",
  backend: "codex",
  max_concurrency: 3,
  active: 1,
  healthy: true,
  circuit_open_until: "",
  breaker_state: "closed",
  cooldown_s: 0,
  probing: false,
};

const config = {
  attempted_at: "",
  successful_at: "",
  source_path: "/etc/refract.toml",
  modification_time: "",
  revision: "r1",
  valid: true,
  latest_error: "",
  last_known_good_revision: "r1",
};

it("renders target details and valid config health with explicit text labels", () => {
  render(<TargetsView targets={[target]} config={config} loading={false} error={null} onNavigate={vi.fn()} />);
  expect(screen.getByRole("heading", { level: 1, name: "Targets" })).toBeInTheDocument();
  expect(screen.getByText("local")).toBeInTheDocument();
  expect(screen.getByText("model-x")).toBeInTheDocument();
  expect(screen.getByText("codex")).toBeInTheDocument();
  expect(screen.getByText("Healthy")).toBeInTheDocument();
  expect(screen.getByText("closed")).toBeInTheDocument();
  expect(screen.getByText("1/3")).toBeInTheDocument();
  expect(screen.getByText("Not open")).toBeInTheDocument();
  expect(screen.getByText("0 s")).toBeInTheDocument();
  expect(screen.getByText("No")).toBeInTheDocument();
  expect(screen.getByText(/Configuration is valid/)).toBeInTheDocument();
  expect(screen.queryByRole("navigation", { name: "Views" })).not.toBeInTheDocument();
  expect(screen.queryByText(/board|card/i)).not.toBeInTheDocument();
});

it("shows invalid config latest_error in an error callout and navigates back to jobs", () => {
  const onNavigate = vi.fn();
  render(<TargetsView targets={[]} config={{ ...config, valid: false, latest_error: "bad config" }} loading={false} error={null} onNavigate={onNavigate} />);

  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("Configuration error");
  expect(alert).toHaveTextContent("bad config");
  expect(alert).toHaveTextContent("/etc/refract.toml");

  fireEvent.click(screen.getByRole("button", { name: "Back to console" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs");
});

it("falls back to a default message when invalid config has no latest_error and shows empty targets state after a good load", () => {
  render(<TargetsView targets={[]} config={{ ...config, valid: false, latest_error: "" }} loading={false} error={null} onNavigate={vi.fn()} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Configuration is not loaded.");
  expect(screen.getByText("No targets configured.")).toBeInTheDocument();
});

it("shows a loading state without claiming no targets", () => {
  render(<TargetsView targets={[]} config={null} loading error={null} onNavigate={vi.fn()} />);
  expect(screen.getByRole("status")).toHaveTextContent("Loading targets…");
  expect(screen.queryByText("No targets configured.")).not.toBeInTheDocument();
});

it("shows an error callout when the initial load fails without claiming no targets", () => {
  render(<TargetsView targets={[]} config={null} loading={false} error="Network down" onNavigate={vi.fn()} />);
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("Network down");
  expect(alert).not.toHaveTextContent("Refresh failed");
  expect(screen.queryByText("No targets configured.")).not.toBeInTheDocument();
});

it("keeps last good targets and config and shows Refresh failed when a later refresh fails", () => {
  render(<TargetsView targets={[target]} config={config} loading={false} error="Daemon restarted" onNavigate={vi.fn()} />);
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("Refresh failed");
  expect(alert).toHaveTextContent("Daemon restarted");
  expect(screen.getByText("local")).toBeInTheDocument();
  expect(screen.getByText(/Configuration is valid/)).toBeInTheDocument();
});

it("sorts unhealthy and open-breaker targets first within and across backend groups", () => {
  const multiTargets = [
    { ...target, id: "anthropic-1", backend: "anthropic", healthy: true, breaker_state: "closed" },
    { ...target, id: "codex-ok", backend: "codex", healthy: true, breaker_state: "closed" },
    { ...target, id: "codex-half", backend: "codex", healthy: true, breaker_state: "half_open", probing: true },
    { ...target, id: "codex-down", backend: "codex", healthy: false, breaker_state: "closed" },
    { ...target, id: "codex-open", backend: "codex", healthy: true, breaker_state: "open", circuit_open_until: "2026-12-08T10:00:00Z", cooldown_s: 60 },
    { ...target, id: "pi-1", backend: "pi", healthy: true, breaker_state: "closed" },
  ];

  const { container } = render(<TargetsView targets={multiTargets} config={config} loading={false} error={null} onNavigate={vi.fn()} />);

  const sections = container.querySelectorAll("section[aria-labelledby]");
  expect(sections).toHaveLength(3);

  const headings = container.querySelectorAll("section[aria-labelledby] > h3");
  expect([...headings].map((h) => h.textContent)).toEqual(["codex · 4 targets · 3 healthy", "anthropic · 1 target · 1 healthy", "pi · 1 target · 1 healthy"]);
  expect(headings[0].id).toBe("backend-0-heading");
  expect(sections[0].getAttribute("aria-labelledby")).toBe("backend-0-heading");

  const codexCards = within(sections[0] as HTMLElement).getAllByRole("article");
  expect(codexCards.map((card) => within(card).getByRole("heading", { level: 4 }).textContent)).toEqual(["codex-down", "codex-open", "codex-half", "codex-ok"]);
  expect(codexCards[0]).toHaveTextContent("Unhealthy");
  expect(codexCards[1]).toHaveTextContent("open");
  expect(codexCards[1]).toHaveTextContent("60 s");
  expect(codexCards[2]).toHaveTextContent("half open");
  expect(codexCards[2]).toHaveTextContent("Yes");

  const grids = container.querySelectorAll(".grid.gap-3.sm\\:grid-cols-2");
  expect(grids).toHaveLength(3);
});
