import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Sidebar } from "./Sidebar";

it("renders Live, Jobs, and Board navigation links with key hints and marks the active view", () => {
  const { rerender } = render(<Sidebar current="jobs" onNavigate={vi.fn()} />);

  const nav = screen.getByRole("navigation", { name: "Views" });
  const live = within(nav).getByRole("link", { name: "Live" });
  const jobs = within(nav).getByRole("link", { name: "Jobs" });
  const board = within(nav).getByRole("link", { name: "Board" });

  expect(live).toHaveAttribute("href", "/dashboard/");
  expect(jobs).toHaveAttribute("href", "/dashboard/jobs");
  expect(board).toHaveAttribute("href", "/dashboard/board");

  expect(live).not.toHaveAttribute("aria-current");
  expect(jobs).toHaveAttribute("aria-current", "page");
  expect(board).not.toHaveAttribute("aria-current");

  expect(within(live).getByText("g l")).toBeInTheDocument();
  expect(within(jobs).getByText("g j")).toBeInTheDocument();
  expect(within(board).getByText("g b")).toBeInTheDocument();

  rerender(<Sidebar current="live" onNavigate={vi.fn()} />);
  expect(screen.getByRole("link", { name: "Live" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current");

  rerender(<Sidebar current="board" onNavigate={vi.fn()} />);
  expect(screen.getByRole("link", { name: "Board" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("link", { name: "Live" })).not.toHaveAttribute("aria-current");
});

it("navigates via onNavigate and prevents default on plain click", () => {
  const onNavigate = vi.fn();
  render(<Sidebar current="jobs" onNavigate={onNavigate} />);

  const board = screen.getByRole("link", { name: "Board" });
  const click = new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 });
  board.dispatchEvent(click);
  expect(click.defaultPrevented).toBe(true);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/board");

  fireEvent.click(screen.getByRole("link", { name: "Live" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/");

  fireEvent.click(screen.getByRole("link", { name: "Jobs" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs");
});

it("uses icon-only classes below the wide breakpoint while keeping accessible names", () => {
  render(<Sidebar current="jobs" onNavigate={vi.fn()} />);
  const sidebar = screen.getByRole("complementary", { name: "Sidebar" });
  expect(sidebar).toHaveClass("w-14", "border-divider");

  const label = screen.getByText("Jobs");
  expect(label).toHaveClass("sr-only", "lg:not-sr-only");

  const hint = screen.getByText("g j");
  expect(hint).toHaveClass("hidden", "lg:inline-block");
});
