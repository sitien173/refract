import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { BoardSummary, JobSummary } from "../api";
import { CommandPalette } from "./CommandPalette";

afterEach(cleanup);

const boards: BoardSummary[] = [{ id: "b1", project: "/work/api", slug: "parser", status: "ACTIVE", current_phase: 1, updated_at: "2026-12-08T09:00:00Z" }];
const jobs = [{ id: "j1", title: "Cancel the old parser", agent: "worker", session: null, project_root: "/work/api", updated_at: "2026-12-08T09:00:00Z" }] as JobSummary[];

function renderPalette() {
  const onNavigate = vi.fn();
  const onOpenChange = vi.fn();
  render(<CommandPalette open onOpenChange={onOpenChange} boards={boards} jobs={jobs} onNavigate={onNavigate} />);
  const input = screen.getByRole("combobox", { name: "Search pages, boards, repositories, and jobs" });
  const options = () => within(screen.getByRole("listbox")).getAllByRole("option");
  const selected = () => options().filter((option) => option.getAttribute("aria-selected") === "true");
  return { input, options, selected, onNavigate, onOpenChange };
}

it("lists the pages and the open boards, with the first one active and no action control", () => {
  const { input, options, selected } = renderPalette();
  expect(screen.getByRole("dialog", { name: "Command palette" })).toBeInTheDocument();
  expect(options().map((option) => option.textContent)).toEqual(["Overview", "Jobs", "Boards", "Memory", "parser"]);
  expect(selected()).toEqual([options()[0]]);
  expect(input).toHaveAttribute("aria-activedescendant", options()[0].id);
  expect(screen.queryByRole("button", { name: /cancel|retry|dismiss|answer/i })).toBeNull();
});

it("moves with the arrow keys, wraps at the ends, and opens the active item with Enter", () => {
  const { input, options, selected, onNavigate, onOpenChange } = renderPalette();
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(selected()).toEqual([options()[4]]);
  fireEvent.keyDown(input, { key: "ArrowDown" });
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(selected()).toEqual([options()[1]]);
  expect(input).toHaveAttribute("aria-activedescendant", options()[1].id);
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onOpenChange).toHaveBeenCalledWith(false);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs");
});

it("offers the search of all jobs for a query that matches nothing, and opens it on a click", () => {
  const { input, options, onNavigate } = renderPalette();
  fireEvent.change(input, { target: { value: "zzz" } });
  expect(options().map((option) => option.textContent)).toEqual(['Search all jobs for "zzz" by ID, project, state, agent, target, or session']);
  fireEvent.click(options()[0]);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?q=zzz");
});

it("asks to close on Escape", () => {
  const { input, onOpenChange } = renderPalette();
  fireEvent.keyDown(input, { key: "Escape" });
  expect(onOpenChange).toHaveBeenCalledWith(false, expect.anything());
});
