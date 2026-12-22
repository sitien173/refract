import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { BoardSummary } from "../api";
import { BoardList } from "./BoardList";

const AT = "2026-12-19T10:00:00Z";

const boards: BoardSummary[] = [
  { id: "b2", project: "/work/web", slug: "redesign", status: "ACTIVE", current_phase: 2, current_phase_title: "Tools", phases_done: 1, phases_total: 3, updated_at: AT },
  { id: "b1", project: "/work/api", slug: "swarm", status: "DONE", current_phase: null, phases_done: 4, phases_total: 4, updated_at: AT },
  { id: "b3", project: "/work/api", slug: "audit", status: "BLOCKED", current_phase: 1, updated_at: AT },
];

function renderList(overrides: Partial<Parameters<typeof BoardList>[0]> = {}) {
  const props = { boards, headingLevel: 2 as const, onNavigate: vi.fn(), ...overrides };
  render(<BoardList {...props} />);
  return props;
}

const row = (slug: string) => screen.getByRole("link", { name: slug }).closest("li") as HTMLElement;

describe("BoardList", () => {
  it("groups boards by project under an h2 Boards heading and opens a board inside the app", () => {
    const props = renderList();
    expect(screen.getByRole("heading", { level: 2, name: "Boards" })).toBeInTheDocument();
    expect(screen.getAllByRole("heading", { level: 3 }).map((h) => h.textContent)).toEqual(["/work/api", "/work/web"]);
    expect(screen.getByRole("region", { name: "Boards" })).toBeInTheDocument();
    const link = screen.getByRole("link", { name: "swarm" });
    expect(link).toHaveAttribute("href", "/dashboard/boards/b1");
    fireEvent.click(link);
    expect(props.onNavigate).toHaveBeenCalledWith("/dashboard/boards/b1");
  });

  it("shows each board as a compact row with status, current phase, phase progress, and an Open board link", () => {
    const props = renderList();
    expect(within(row("redesign")).getByText("Active")).toBeInTheDocument();
    expect(row("redesign")).toHaveTextContent("Phase 2: Tools · 1 of 3 phases done");
    expect(within(row("swarm")).getByText("Done")).toBeInTheDocument();
    expect(row("swarm")).toHaveTextContent("No current phase · 4 of 4 phases done");
    expect(within(row("audit")).getByText("Blocked")).toHaveClass("bg-warning-surface");
    expect(row("audit")).toHaveTextContent("Phase 1");
    expect(row("audit")).not.toHaveTextContent("phases done");

    const open = within(row("redesign")).getByRole("link", { name: "Open board redesign" });
    expect(open).toHaveAttribute("href", "/dashboard/boards/b2");
    fireEvent.click(open);
    expect(props.onNavigate).toHaveBeenCalledWith("/dashboard/boards/b2");
  });

  it("uses an h1 Boards heading and h2 project headings at level 1", () => {
    renderList({ headingLevel: 1 });
    expect(screen.getByRole("heading", { level: 1, name: "Boards" })).toBeInTheDocument();
    expect(screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent)).toEqual(["/work/api", "/work/web"]);
  });

  it("shows an empty message and an error", () => {
    renderList({ boards: [], error: "Boards failed" });
    expect(screen.getByText("No boards yet. A plan run creates one.")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("Boards failed");
  });

  it("shows a loading message before the first list arrives", () => {
    renderList({ boards: null, loading: true });
    expect(screen.getByText("Loading boards")).toBeInTheDocument();
  });
});
