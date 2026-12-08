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

it("renders one targets table with 9 column headers, summary line, row header, status dots with text, and valid config health", () => {
  const { container } = render(<TargetsView targets={[target]} config={config} loading={false} error={null} onNavigate={vi.fn()} />);
  expect(screen.getByRole("heading", { level: 1, name: "Targets" })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: "Target list" })).toBeInTheDocument();
  expect(screen.queryByRole("heading", { level: 2, name: "Targets" })).not.toBeInTheDocument();
  expect(screen.getByText("1 target, 1 healthy")).toBeInTheDocument();
  expect(screen.queryAllByRole("article")).toHaveLength(0);

  const main = screen.getByRole("main");
  expect(main).not.toHaveClass("max-w-4xl");
  expect(main).toHaveClass("max-w-[1600px]");

  const table = screen.getByRole("table", { name: "Targets" });
  expect(table.parentElement).toHaveClass("max-h-[70vh]", "overflow-auto");

  const thead = table.querySelector("thead");
  expect(thead).not.toBeNull();
  expect(thead).toHaveClass("sticky", "top-0");

  const columnHeaders = within(table).getAllByRole("columnheader");
  expect(columnHeaders.map((th) => th.textContent)).toEqual(["Target", "Backend", "Model", "Health", "Breaker", "Active / Max", "Cooldown (s)", "Open until", "Probing"]);
  for (const th of columnHeaders) {
    expect(th).toHaveAttribute("scope", "col");
  }

  const bodyRows = container.querySelectorAll("tbody tr");
  expect(bodyRows).toHaveLength(1);
  const row = bodyRows[0] as HTMLElement;
  const rowHeader = within(row).getByRole("rowheader");
  expect(rowHeader).toHaveTextContent("local");
  expect(rowHeader).toHaveAttribute("scope", "row");

  const cells = within(row).getAllByRole("cell");
  expect(cells.map((cell) => cell.textContent)).toEqual(["codex", "model-x", "Healthy", "closed", "1/3", "0", "-", "No"]);
  expect(cells[2].querySelector('[aria-hidden="true"]')).toHaveClass("bg-success");
  expect(cells[3].querySelector('[aria-hidden="true"]')).toHaveClass("bg-success");
  expect(cells[4]).toHaveClass("tabular-nums");
  expect(cells[5]).toHaveClass("tabular-nums");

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

it("orders rows by attention rank, backend, and ID with left accents, local open-until formatting, and summary counts", () => {
  const openIso = "2026-12-08T10:00:00Z";
  const multiTargets = [
    { ...target, id: "anthropic-1", backend: "anthropic", healthy: true, breaker_state: "closed" },
    { ...target, id: "codex-ok", backend: "codex", healthy: true, breaker_state: "closed" },
    { ...target, id: "codex-half", backend: "codex", healthy: true, breaker_state: "half_open", probing: true },
    { ...target, id: "pi-open", backend: "pi", healthy: true, breaker_state: "open", circuit_open_until: openIso, cooldown_s: 30 },
    { ...target, id: "codex-down", backend: "codex", healthy: false, breaker_state: "closed" },
    { ...target, id: "codex-open", backend: "codex", healthy: true, breaker_state: "open", circuit_open_until: openIso, cooldown_s: 60 },
  ];

  const { container } = render(<TargetsView targets={multiTargets} config={config} loading={false} error={null} onNavigate={vi.fn()} />);

  expect(screen.getByText("6 targets, 5 healthy")).toBeInTheDocument();
  expect(screen.queryAllByRole("article")).toHaveLength(0);
  expect(container.querySelectorAll("section[aria-labelledby]")).toHaveLength(0);

  const bodyRows = Array.from(container.querySelectorAll<HTMLTableRowElement>("tbody tr"));
  expect(bodyRows.map((row) => within(row).getByRole("rowheader").textContent)).toEqual(["codex-down", "codex-open", "pi-open", "codex-half", "anthropic-1", "codex-ok"]);

  // Rank 0 rows (unhealthy or open breaker): red left accent.
  for (const idx of [0, 1, 2]) {
    expect(bodyRows[idx]).toHaveAttribute("data-attention", "error");
    expect(bodyRows[idx]).toHaveClass("border-l-4", "border-l-destructive");
  }
  const downCells = within(bodyRows[0]).getAllByRole("cell");
  expect(downCells[2]).toHaveTextContent("Unhealthy");
  expect(downCells[2].querySelector('[aria-hidden="true"]')).toHaveClass("bg-destructive");
  expect(downCells[6]).toHaveTextContent("-");

  const openCells = within(bodyRows[1]).getAllByRole("cell");
  expect(openCells[3]).toHaveTextContent("open");
  expect(openCells[3].querySelector('[aria-hidden="true"]')).toHaveClass("bg-destructive");
  expect(openCells[5]).toHaveTextContent("60");
  const openTime = openCells[6].querySelector("time");
  expect(openTime).not.toBeNull();
  expect(openTime).toHaveAttribute("dateTime", openIso);
  expect(openTime?.textContent).not.toBe("-");
  expect(openTime?.textContent).not.toBe(openIso);

  // Rank 1 row (other non-closed breaker): yellow left accent.
  expect(bodyRows[3]).toHaveAttribute("data-attention", "warning");
  expect(bodyRows[3]).toHaveClass("border-l-4", "border-l-warning");
  const halfCells = within(bodyRows[3]).getAllByRole("cell");
  expect(halfCells[3]).toHaveTextContent("half open");
  expect(halfCells[3].querySelector('[aria-hidden="true"]')).toHaveClass("bg-warning");
  expect(halfCells[7]).toHaveTextContent("Yes");

  // Rank 2 rows (healthy + closed): neutral accent.
  for (const idx of [4, 5]) {
    expect(bodyRows[idx]).toHaveAttribute("data-attention", "normal");
    expect(bodyRows[idx]).not.toHaveClass("border-l-destructive");
    expect(bodyRows[idx]).not.toHaveClass("border-l-warning");
  }
});

it("falls back for empty model and unparseable open-until values and renders no sort or expansion controls", () => {
  const { container } = render(
    <TargetsView
      targets={[{ ...target, id: "custom-1", model: "", circuit_open_until: "not-a-timestamp", breaker_state: "open" }]}
      config={config}
      loading={false}
      error={null}
      onNavigate={vi.fn()}
    />,
  );
  const table = screen.getByRole("table", { name: "Targets" });
  expect(within(table).queryAllByRole("button")).toHaveLength(0);
  expect(table.querySelectorAll("details")).toHaveLength(0);

  const row = container.querySelector("tbody tr") as HTMLElement;
  const cells = within(row).getAllByRole("cell");
  expect(cells[1]).toHaveTextContent("-");
  expect(cells[6]).toHaveTextContent("not-a-timestamp");
});
