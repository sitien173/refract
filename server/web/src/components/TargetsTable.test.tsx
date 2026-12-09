import { render, screen, within } from "@testing-library/react";
import { expect, it } from "vitest";
import type { ConfigHealth, TargetsResponse, TargetView } from "../api";
import { TargetsTable } from "./TargetsTable";

const target: TargetView = {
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

const config: ConfigHealth = {
  attempted_at: "",
  successful_at: "",
  source_path: "/etc/refract.toml",
  modification_time: "",
  revision: "r1",
  valid: true,
  latest_error: "",
  last_known_good_revision: "r1",
};

const response = (targets: TargetView[], overrides: Partial<ConfigHealth> = {}): TargetsResponse => ({ targets, config: { ...config, ...overrides } });

it("renders one targets table with 9 column headers, summary line, row header, status dots with text, and valid configuration health", () => {
  const { container } = render(<TargetsTable targets={response([target])} loading={false} error={null} />);

  const listPanel = screen.getByRole("region", { name: "Target list" });
  expect(within(listPanel).getByText("1 target, 1 healthy")).toBeInTheDocument();
  expect(screen.queryAllByRole("article")).toHaveLength(0);

  const table = screen.getByRole("table", { name: "Targets" });
  expect(table.parentElement).toHaveClass("max-h-[70vh]", "overflow-auto");
  const thead = table.querySelector("thead");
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

  const health = screen.getByRole("region", { name: "Configuration health" });
  expect(health).toHaveTextContent("Valid");
  expect(health).toHaveTextContent("/etc/refract.toml");
  expect(health).toHaveTextContent("r1");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("shows invalid config latest_error in an error callout and in the configuration health panel", () => {
  render(<TargetsTable targets={response([], { valid: false, latest_error: "bad config" })} loading={false} error={null} />);

  expect(screen.getByRole("region", { name: "Configuration health" })).toHaveTextContent("Not valid");
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("Configuration error");
  expect(alert).toHaveTextContent("bad config");
  expect(alert).toHaveTextContent("/etc/refract.toml");
});

it("falls back to a default message when invalid config has no latest_error and shows the empty state after a good load", () => {
  render(<TargetsTable targets={response([], { valid: false, latest_error: "" })} loading={false} error={null} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Configuration is not loaded.");
  expect(screen.getByText("No targets configured.")).toBeInTheDocument();
});

it("shows a loading state without claiming no targets", () => {
  render(<TargetsTable targets={null} loading error={null} />);
  expect(screen.getAllByRole("status").map((status) => status.textContent)).toEqual(["Loading…", "Loading targets…"]);
  expect(screen.queryByText("No targets configured.")).not.toBeInTheDocument();
});

it("shows the error in each panel when the initial load fails without claiming no targets", () => {
  render(<TargetsTable targets={null} loading={false} error="Network down" />);
  const alerts = screen.getAllByRole("alert");
  expect(alerts).toHaveLength(2);
  for (const alert of alerts) {
    expect(alert).toHaveTextContent("Network down");
    expect(alert).not.toHaveTextContent("Refresh failed");
  }
  expect(screen.queryByText("No targets configured.")).not.toBeInTheDocument();
});

it("keeps last good targets and config and shows Refresh failed when a later refresh fails", () => {
  render(<TargetsTable targets={response([target])} loading={false} error="Daemon restarted" />);
  const alerts = screen.getAllByRole("alert");
  expect(alerts).toHaveLength(2);
  for (const alert of alerts) {
    expect(alert).toHaveTextContent("Refresh failed: Daemon restarted");
  }
  expect(screen.getByText("local")).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Configuration health" })).toHaveTextContent("Valid");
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

  const { container } = render(<TargetsTable targets={response(multiTargets)} loading={false} error={null} />);

  expect(screen.getByText("6 targets, 5 healthy")).toBeInTheDocument();
  const bodyRows = Array.from(container.querySelectorAll<HTMLTableRowElement>("tbody tr"));
  expect(bodyRows.map((row) => within(row).getByRole("rowheader").textContent)).toEqual(["codex-down", "codex-open", "pi-open", "codex-half", "anthropic-1", "codex-ok"]);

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
  expect(openTime).toHaveAttribute("dateTime", openIso);
  expect(openTime?.textContent).not.toBe("-");
  expect(openTime?.textContent).not.toBe(openIso);

  expect(bodyRows[3]).toHaveAttribute("data-attention", "warning");
  expect(bodyRows[3]).toHaveClass("border-l-4", "border-l-warning");
  const halfCells = within(bodyRows[3]).getAllByRole("cell");
  expect(halfCells[3]).toHaveTextContent("half open");
  expect(halfCells[3].querySelector('[aria-hidden="true"]')).toHaveClass("bg-warning");
  expect(halfCells[7]).toHaveTextContent("Yes");

  for (const idx of [4, 5]) {
    expect(bodyRows[idx]).toHaveAttribute("data-attention", "normal");
    expect(bodyRows[idx]).not.toHaveClass("border-l-destructive");
    expect(bodyRows[idx]).not.toHaveClass("border-l-warning");
  }
});

it("falls back for empty model and unparseable open-until values and renders no sort or expansion controls", () => {
  const { container } = render(
    <TargetsTable targets={response([{ ...target, id: "custom-1", model: "", circuit_open_until: "not-a-timestamp", breaker_state: "open" }])} loading={false} error={null} />,
  );
  const table = screen.getByRole("table", { name: "Targets" });
  expect(within(table).queryAllByRole("button")).toHaveLength(0);
  expect(table.querySelectorAll("details")).toHaveLength(0);

  const row = container.querySelector("tbody tr") as HTMLElement;
  const cells = within(row).getAllByRole("cell");
  expect(cells[1]).toHaveTextContent("-");
  expect(cells[6]).toHaveTextContent("not-a-timestamp");
});
