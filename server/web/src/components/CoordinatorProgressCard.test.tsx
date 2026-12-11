import { render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { CoordinatorProgress } from "../api";
import { CoordinatorProgressCard } from "./CoordinatorProgressCard";

function makeSnapshot(overrides: Partial<CoordinatorProgress> = {}): CoordinatorProgress {
  return {
    repo_root: "/home/dev/projects/refract",
    title: "Implement Phase 4",
    steps: [
      { title: "Extend schemas", status: "done" },
      { title: "Build progress card", status: "in_progress" },
      { title: "Run verification", status: "pending" },
    ],
    first_seen_at: "2026-12-10T09:00:00+00:00",
    updated_at: "2026-12-10T09:05:00+00:00",
    finished_at: null,
    ...overrides,
  };
}

describe("CoordinatorProgressCard", () => {
  it("renders title, done/total count, folder name with full root tooltip, current step, and styled checklist", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot()} />);

    const card = screen.getByRole("article", { name: "Implement Phase 4" });
    expect(within(card).getByRole("heading", { name: "Implement Phase 4" })).toBeInTheDocument();
    expect(within(card).getByText("1/3")).toBeInTheDocument();

    const repoLabel = within(card).getByText("refract");
    expect(repoLabel).toHaveAttribute("title", "/home/dev/projects/refract");

    expect(within(card).getByText(/Current:/)).toHaveTextContent("Current: Build progress card");

    const checklist = within(card).getByRole("region", { name: "Implement Phase 4 steps" });
    expect(within(card).queryByRole("region", { name: "Steps" })).toBeNull();
    const items = within(checklist).getAllByRole("listitem");
    expect(items).toHaveLength(3);
    expect(items[0]).toHaveAttribute("data-status", "done");
    expect(items[0]).toHaveTextContent("Done: Extend schemas");
    expect(items[1]).toHaveAttribute("data-status", "in_progress");
    expect(items[1]).toHaveTextContent("In progress: Build progress card");
    expect(items[2]).toHaveAttribute("data-status", "pending");
    expect(items[2]).toHaveTextContent("Pending: Run verification");
  });

  it("picks current step as first in_progress, else first failed, else first pending, else omits it", () => {
    const { rerender } = render(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "First fail", status: "failed" },
            { title: "Active step", status: "in_progress" },
            { title: "Queued step", status: "pending" },
          ],
        })}
      />,
    );
    expect(screen.getByText(/Current:/)).toHaveTextContent("Current: Active step");

    rerender(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "Step A", status: "done" },
            { title: "Step B", status: "failed" },
            { title: "Step C", status: "pending" },
          ],
        })}
      />,
    );
    expect(screen.getByText(/Current:/)).toHaveTextContent("Current: Step B");

    rerender(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "Step A", status: "done" },
            { title: "Step B", status: "skipped" },
            { title: "Step C", status: "pending" },
          ],
        })}
      />,
    );
    expect(screen.getByText(/Current:/)).toHaveTextContent("Current: Step C");

    rerender(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "Step A", status: "done" },
            { title: "Step B", status: "skipped" },
          ],
          finished_at: "2026-12-10T09:10:00+00:00",
        })}
      />,
    );
    expect(screen.getByText("1/2")).toBeInTheDocument();
    expect(screen.queryByText(/Current:/)).not.toBeInTheDocument();
    expect(screen.getByText("Step B")).toHaveClass("line-through");
  });

  it("extracts folder name from Windows paths with full root tooltip and handles duplicate step titles", () => {
    render(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          repo_root: "C:\\Users\\dev\\work\\my-app",
          steps: [
            { title: "Check", status: "done" },
            { title: "Check", status: "failed" },
          ],
        })}
      />,
    );
    const repoLabel = screen.getByText("my-app");
    expect(repoLabel).toHaveAttribute("title", "C:\\Users\\dev\\work\\my-app");
    const items = screen.getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[1]).toHaveAttribute("data-status", "failed");
  });

  it("gives each progress card a distinct steps region label instead of a shared Steps landmark", () => {
    render(
      <>
        <CoordinatorProgressCard snapshot={makeSnapshot({ title: "Phase A", repo_root: "/work/a" })} />
        <CoordinatorProgressCard snapshot={makeSnapshot({ title: "Phase B", repo_root: "/work/b" })} />
      </>,
    );
    expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();
    expect(screen.getByRole("region", { name: "Phase A steps" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Phase B steps" })).toBeInTheDocument();
  });

  it("renders step children from renderStepChildren inside the matching step of the steps region", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot()} renderStepChildren={(step, index) => (index === 1 ? <p>{`jobs of ${step.title}`}</p> : null)} />);
    const checklist = screen.getByRole("region", { name: "Implement Phase 4 steps" });
    const items = within(checklist).getAllByRole("listitem");
    expect(within(items[1]).getByText("jobs of Build progress card")).toBeInTheDocument();
    expect(within(checklist).getAllByText(/jobs of/)).toHaveLength(1);
  });
});
