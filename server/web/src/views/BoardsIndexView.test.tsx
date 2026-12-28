import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { BoardSummary } from "../api";
import { BoardsIndexView } from "./BoardsIndexView";

const summary = (id: string, project: string, status: string): BoardSummary => ({ id, project, slug: id, status, current_phase: null, updated_at: "2026-12-01T00:00:00Z" });
// 17 done boards across 4 repositories, and one active board.
const done = Array.from({ length: 17 }, (_, i) => summary(`done-${i}`, `/work/repo-${i % 4}`, "DONE"));
const boards = [...done, summary("live", "/work/repo-0", "ACTIVE")];

it("lists the open boards first and collapses the done boards under one group for each repository", () => {
  const onNavigate = vi.fn();
  render(<BoardsIndexView boards={boards} onNavigate={onNavigate} />);

  expect(screen.getByRole("main")).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 1, name: "Boards" })).toBeInTheDocument();
  const open = screen.getByRole("region", { name: "Boards" });
  expect(within(open).getByRole("link", { name: "live" })).toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "done-0" })).not.toBeInTheDocument();

  const groups = screen.getAllByRole("button", { name: /^Done \(/ });
  expect(groups.map((button) => button.textContent)).toEqual(["Done (5) /work/repo-0", "Done (4) /work/repo-1", "Done (4) /work/repo-2", "Done (4) /work/repo-3"]);
  for (const button of groups) expect(button).toHaveAttribute("aria-expanded", "false");
  expect(open.compareDocumentPosition(groups[0]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  fireEvent.click(groups[1]);
  expect(groups[1]).toHaveAttribute("aria-expanded", "true");
  fireEvent.click(screen.getByRole("link", { name: "done-1" }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/boards/done-1");
  expect(screen.queryByRole("link", { name: "done-0" })).not.toBeInTheDocument();
});

it("shows only the done groups when no board is open", () => {
  render(<BoardsIndexView boards={done} onNavigate={vi.fn()} />);
  expect(screen.getByText("No open boards.")).toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: /^Done \(/ })).toHaveLength(4);
});

it("shows loading, an error, and the empty message", () => {
  const { rerender } = render(<BoardsIndexView boards={null} loading onNavigate={vi.fn()} />);
  expect(screen.getByText("Loading boards")).toBeInTheDocument();
  rerender(<BoardsIndexView boards={[]} error="Boards failed" onNavigate={vi.fn()} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Boards failed");
  expect(screen.getByText("No boards yet. A plan run creates one.")).toBeInTheDocument();
});
