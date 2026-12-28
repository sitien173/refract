import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { BoardSummary } from "../api";
import { Sidebar, type SidebarProps } from "./Sidebar";

afterEach(cleanup);

const board = (index: number, status: string): BoardSummary => ({
  id: `b${index}`,
  project: "/repo",
  slug: `plan-${index}`,
  status,
  current_phase: index,
  current_phase_title: null,
  updated_at: `2026-12-${String(index + 1).padStart(2, "0")}T00:00:00Z`,
});

const props: SidebarProps = { view: "overview", attentionCount: 0, boards: null, quotas: null, live: true, remote: false, onNavigate: vi.fn() };
const views = () => screen.getByRole("navigation", { name: "Views" });

it("holds the Overview, Jobs, Boards, and Memory links with each count beside its link", () => {
  render(<Sidebar {...props} attentionCount={2} boards={[board(1, "ACTIVE"), board(2, "BLOCKED"), board(3, "DONE")]} />);
  const links = within(views()).getAllByRole("link");
  expect(links.map((link) => link.textContent)).toEqual(["Overview", "Jobs", "Boards", "Memory"]);
  expect(links[2]).toHaveAttribute("href", "/dashboard/boards");
  const waiting = within(views()).getAllByText("2")[0];
  expect(waiting).toHaveTextContent("2 waiting");
  expect(links[0]).not.toContainElement(waiting);
  expect(links[2].nextElementSibling).toHaveTextContent("2 open");
});

it("shows no counts while the boards load", () => {
  render(<Sidebar {...props} />);
  expect(views()).toHaveTextContent(/^OverviewJobsBoardsMemory$/);
});

it("marks Boards as current on the Boards page and on a board page", () => {
  const { rerender } = render(<Sidebar {...props} view="boards-index" />);
  for (const view of ["boards-index", "boards"] as const) {
    rerender(<Sidebar {...props} view={view} />);
    expect(screen.getByRole("link", { name: "Boards" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("link", { name: "Overview" })).not.toHaveAttribute("aria-current");
  }
});

it("lists at most 5 open boards, the latest update first, and no done board", () => {
  const onNavigate = vi.fn();
  const boards = [...Array.from({ length: 6 }, (_, i) => board(i + 1, "ACTIVE")), ...Array.from({ length: 17 }, (_, i) => board(i + 7, "DONE"))];
  render(<Sidebar {...props} boards={boards} onNavigate={onNavigate} />);
  const links = within(screen.getByRole("navigation", { name: "Open boards" })).getAllByRole("link");
  expect(links.map((link) => link.getAttribute("href"))).toEqual([6, 5, 4, 3, 2].map((i) => `/dashboard/boards/b${i}`));
  expect(links[0]).toHaveAccessibleName("plan-6, phase 6, Active");
  fireEvent.click(links[0]);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/boards/b6");
});

it("hides the Open boards group without an open board", () => {
  render(<Sidebar {...props} boards={[board(1, "DONE")]} />);
  expect(screen.queryByRole("navigation", { name: "Open boards" })).not.toBeInTheDocument();
});

it("marks the current link with the selected surface", () => {
  render(<Sidebar {...props} view="console" />);
  expect(screen.getByRole("link", { name: "Jobs" })).toHaveClass("bg-selected", "text-foreground");
  expect(screen.getByRole("link", { name: "Overview" })).not.toHaveClass("bg-selected");
});

it("shows the shortcut hint in the sidebar form only, outside the accessible name", () => {
  render(<Sidebar {...props} onOpenPalette={vi.fn()} />);
  const trigger = screen.getByRole("button", { name: "Open command palette" });
  const hint = within(trigger).getByText("Ctrl+K");
  expect(hint).toHaveClass("hidden", "lg:inline");
  expect(hint).toHaveAttribute("aria-hidden", "true");
});

it("renders the palette button only with a handler and Log out only for a remote session", () => {
  const onOpenPalette = vi.fn();
  const onLogout = vi.fn();
  const { rerender } = render(<Sidebar {...props} onLogout={onLogout} />);
  expect(screen.queryByRole("button", { name: "Open command palette" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Log out" })).not.toBeInTheDocument();

  rerender(<Sidebar {...props} remote onLogout={onLogout} onOpenPalette={onOpenPalette} />);
  fireEvent.click(screen.getByRole("button", { name: "Open command palette" }));
  fireEvent.click(screen.getByRole("button", { name: "Log out" }));
  expect(onOpenPalette).toHaveBeenCalledTimes(1);
  expect(onLogout).toHaveBeenCalledTimes(1);
});
