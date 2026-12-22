import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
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
    branch: null,
    ...overrides,
  };
}

const NOW_MS = Date.parse("2026-12-10T09:05:00+00:00");
const props = { nowMs: NOW_MS, offsetMs: 0 };

describe("CoordinatorProgressCard", () => {
  it("renders title, steps done in words with a progress bar, full path with root tooltip, current step, and styled checklist", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot()} {...props} />);

    const card = screen.getByRole("article", { name: "Implement Phase 4" });
    expect(within(card).getByRole("heading", { name: "Implement Phase 4" })).toBeInTheDocument();
    expect(within(card).getByText("1 of 3 steps done")).toBeInTheDocument();
    const bar = within(card).getByRole("progressbar", { name: "Implement Phase 4 progress" });
    expect(bar).toHaveAttribute("aria-valuenow", "33");
    expect(bar).toHaveAttribute("aria-valuetext", "1 of 3 steps done");
    expect(within(card).queryByText("1/3")).toBeNull();

    const repoLabel = within(card).getByText("refract");
    expect(within(card).getByTitle("/home/dev/projects/refract")).toContainElement(repoLabel);

    expect(within(card).getByTestId("coordinator-current")).toHaveTextContent("Current step: Build progress card");

    const checklist = within(card).getByRole("region", { name: "Implement Phase 4 steps" });
    expect(within(card).queryByRole("region", { name: "Steps" })).toBeNull();
    const items = within(checklist)
      .getAllByRole("listitem")
      .filter((li) => li.hasAttribute("data-status"));
    expect(items).toHaveLength(3);
    expect(items[0]).toHaveAttribute("data-status", "done");
    expect(items[0]).toHaveTextContent("Done: Extend schemas");
    expect(items[1]).toHaveAttribute("data-status", "in_progress");
    expect(items[1]).toHaveTextContent("In progress: Build progress card");
    expect(items[2]).toHaveAttribute("data-status", "pending");
    expect(items[2]).toHaveTextContent("Pending: Run verification");
  });

  it("picks current step as first in_progress, else first failed, else first pending, else shows None", () => {
    const { rerender } = render(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "First fail", status: "failed" },
            { title: "Active step", status: "in_progress" },
            { title: "Queued step", status: "pending" },
          ],
        })}
        {...props}
      />,
    );
    expect(screen.getByTestId("coordinator-current")).toHaveTextContent("Current step: Active step");

    rerender(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "Step A", status: "done" },
            { title: "Step B", status: "failed" },
            { title: "Step C", status: "pending" },
          ],
        })}
        {...props}
      />,
    );
    expect(screen.getByTestId("coordinator-current")).toHaveTextContent("Current step: Step B Failed");

    rerender(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "Step A", status: "done" },
            { title: "Step B", status: "skipped" },
            { title: "Step C", status: "pending" },
          ],
        })}
        {...props}
      />,
    );
    expect(screen.getByTestId("coordinator-current")).toHaveTextContent("Current step: Step C Pending");

    rerender(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          steps: [
            { title: "Step A", status: "done" },
            { title: "Step B", status: "skipped" },
          ],
          finished_at: "2026-12-10T09:10:00+00:00",
        })}
        {...props}
      />,
    );
    expect(screen.getByText("1 of 2 steps done")).toBeInTheDocument();
    expect(screen.getByTestId("coordinator-current")).toHaveTextContent("Current step: None");
    expect(screen.getByText("Step B")).toHaveClass("line-through");
  });

  it("splits Windows paths into parent and last folder with full root tooltip and handles duplicate step titles", () => {
    render(
      <CoordinatorProgressCard
        snapshot={makeSnapshot({
          repo_root: "C:\\Users\\dev\\work\\my-app",
          steps: [
            { title: "Check", status: "done" },
            { title: "Check", status: "failed" },
          ],
        })}
        {...props}
      />,
    );
    expect(screen.getByText("C:\\Users\\dev\\work\\")).toBeInTheDocument();
    expect(screen.getByTitle("C:\\Users\\dev\\work\\my-app")).toContainElement(screen.getByText("my-app"));
    const items = screen.getAllByRole("listitem").filter((li) => li.hasAttribute("data-status"));
    expect(items).toHaveLength(2);
    expect(items[1]).toHaveAttribute("data-status", "failed");
  });

  it("keeps the path line inside the card: the parent shrinks first and the last folder truncates only after that", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot({ repo_root: "/home/dev/very/long/parent/path/refract" })} {...props} />);
    const parent = screen.getByText("/home/dev/very/long/parent/path/");
    const folder = screen.getByText("refract");
    const shrinkFactor = (el: HTMLElement) => Number(/(?:^|\s)shrink-\[(\d+)\](?:\s|$)/.exec(el.className)?.[1] ?? (el.classList.contains("shrink-0") ? 0 : 1));

    for (const el of [parent, folder]) {
      expect(el).toHaveClass("min-w-0", "truncate");
    }
    expect(folder).not.toHaveClass("shrink-0");
    expect(shrinkFactor(folder)).toBeGreaterThan(0);
    expect(shrinkFactor(parent)).toBeGreaterThan(shrinkFactor(folder));
    expect(screen.getByTitle("/home/dev/very/long/parent/path/refract")).toHaveClass("min-w-0");
  });

  it("splits a forward-slash Windows path into the parent part and the last folder", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot({ repo_root: "C:/work/repo" })} {...props} />);
    expect(screen.getByText("C:/work/")).toBeInTheDocument();
    expect(screen.getByText("repo")).toBeInTheDocument();
    expect(screen.getByTitle("C:/work/repo")).toBeInTheDocument();
  });

  it("shows the branch only for a non-empty string", () => {
    const { rerender } = render(<CoordinatorProgressCard snapshot={makeSnapshot({ branch: "feat/adaptive" })} {...props} />);
    expect(screen.getByText("feat/adaptive")).toBeInTheDocument();

    for (const branch of [null, undefined, ""]) {
      rerender(<CoordinatorProgressCard snapshot={makeSnapshot({ branch })} {...props} />);
      expect(screen.queryByText("feat/adaptive")).toBeNull();
      expect(screen.queryByTestId("coordinator-branch")).toBeNull();
    }
  });

  it("shows live elapsed time from first_seen_at that follows the client time and the server clock offset", () => {
    const { rerender } = render(<CoordinatorProgressCard snapshot={makeSnapshot({ first_seen_at: "2026-12-10T09:03:15+00:00" })} {...props} />);
    expect(screen.getByTestId("coordinator-elapsed")).toHaveTextContent("1m 45s");

    rerender(<CoordinatorProgressCard snapshot={makeSnapshot({ first_seen_at: "2026-12-10T09:03:15+00:00" })} nowMs={NOW_MS + 15_000} offsetMs={0} />);
    expect(screen.getByTestId("coordinator-elapsed")).toHaveTextContent("2m 00s");

    rerender(<CoordinatorProgressCard snapshot={makeSnapshot({ first_seen_at: "2026-12-10T09:03:15+00:00" })} nowMs={NOW_MS} offsetMs={60_000} />);
    expect(screen.getByTestId("coordinator-elapsed")).toHaveTextContent("2m 45s");
  });

  it("freezes elapsed at finished_at minus first_seen_at once the run is finished", () => {
    const snapshot = makeSnapshot({ first_seen_at: "2026-12-10T09:00:00+00:00", finished_at: "2026-12-10T09:02:05+00:00" });
    const { rerender } = render(<CoordinatorProgressCard snapshot={snapshot} {...props} />);
    expect(screen.getByTestId("coordinator-elapsed")).toHaveTextContent("2m 05s");

    rerender(<CoordinatorProgressCard snapshot={snapshot} nowMs={NOW_MS + 3_600_000} offsetMs={0} />);
    expect(screen.getByTestId("coordinator-elapsed")).toHaveTextContent("2m 05s");
  });

  it("hides elapsed when a timestamp is invalid", () => {
    const { rerender } = render(<CoordinatorProgressCard snapshot={makeSnapshot({ first_seen_at: "not a date" })} {...props} />);
    expect(screen.queryByTestId("coordinator-elapsed")).toBeNull();

    rerender(<CoordinatorProgressCard snapshot={makeSnapshot({ finished_at: "not a date" })} {...props} />);
    expect(screen.queryByTestId("coordinator-elapsed")).toBeNull();
  });

  it("gives each progress card a distinct steps region label instead of a shared Steps landmark", () => {
    render(
      <>
        <CoordinatorProgressCard snapshot={makeSnapshot({ title: "Phase A", repo_root: "/work/a" })} {...props} />
        <CoordinatorProgressCard snapshot={makeSnapshot({ title: "Phase B", repo_root: "/work/b" })} {...props} />
      </>,
    );
    expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();
    expect(screen.getByRole("region", { name: "Phase A steps" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Phase B steps" })).toBeInTheDocument();
  });

  it("renders step children from renderStepChildren inside the matching step of the steps region", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot()} {...props} renderStepChildren={(step, index) => (index === 1 ? <p>{`jobs of ${step.title}`}</p> : null)} />);
    const checklist = screen.getByRole("region", { name: "Implement Phase 4 steps" });
    const items = within(checklist)
      .getAllByRole("listitem")
      .filter((li) => li.hasAttribute("data-status"));
    expect(within(items[1]).getByText("jobs of Build progress card")).toBeInTheDocument();
    expect(within(checklist).getAllByText(/jobs of/)).toHaveLength(1);
  });

  it("starts with the steps expanded and collapses and expands them from the Steps summary", () => {
    const { container, rerender } = render(<CoordinatorProgressCard snapshot={makeSnapshot()} {...props} />);
    const details = container.querySelector("details");
    if (!details) throw new Error("missing details");
    expect(details.open).toBe(true);

    details.open = false;
    fireEvent(details, new Event("toggle"));
    rerender(<CoordinatorProgressCard snapshot={makeSnapshot()} nowMs={NOW_MS + 1_000} offsetMs={0} />);
    expect(details.open).toBe(false);

    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(details.open).toBe(true);
    expect(screen.getByText("Steps", { selector: "summary span" })).toBeInTheDocument();
  });

  it("shows a Close button only with onClose and calls onClose when clicked", () => {
    const { rerender } = render(<CoordinatorProgressCard snapshot={makeSnapshot()} {...props} />);
    expect(screen.queryByRole("button", { name: "Close Implement Phase 4" })).toBeNull();

    const onClose = vi.fn();
    rerender(<CoordinatorProgressCard snapshot={makeSnapshot()} {...props} onClose={onClose} />);
    fireEvent.click(screen.getByRole("button", { name: "Close Implement Phase 4" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("folds the leading done steps into one collapsed row and keeps the current and pending steps visible", () => {
    const snapshot = makeSnapshot({
      steps: [
        { title: "Phase 1", status: "done" },
        { title: "Phase 2", status: "done" },
        { title: "Phase 3", status: "in_progress" },
        { title: "Phase 4", status: "pending" },
      ],
    });
    render(<CoordinatorProgressCard snapshot={snapshot} {...props} />);
    const checklist = screen.getByRole("region", { name: "Implement Phase 4 steps" });
    const summary = within(checklist).getByText("Steps 1 to 2 done");
    const done = summary.closest("details") as HTMLDetailsElement;
    expect(done.open).toBe(false);
    expect(done).toContainElement(within(checklist).getByText("Phase 1"));
    expect(done).toContainElement(within(checklist).getByText("Phase 2"));
    expect(done).not.toContainElement(within(checklist).getByText("Phase 3"));
    expect(done).not.toContainElement(within(checklist).getByText("Phase 4"));
    expect(screen.getByText("2 of 4 steps done")).toBeInTheDocument();

    fireEvent.click(summary);
    done.open = true;
    fireEvent(done, new Event("toggle"));
    expect(done.open).toBe(true);
  });

  it("shows No steps reported and no progress bar for a plan without steps", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot({ steps: [] })} {...props} />);
    expect(screen.getByText("No steps reported")).toBeInTheDocument();
    expect(screen.queryByRole("progressbar")).toBeNull();
    expect(screen.getByTestId("coordinator-current")).toHaveTextContent("Current step: None");
  });

  it("renders actions below the progress bar", () => {
    render(<CoordinatorProgressCard snapshot={makeSnapshot()} {...props} actions={<a href="/dashboard/jobs">Open console</a>} />);
    const link = screen.getByRole("link", { name: "Open console" });
    expect(screen.getByRole("progressbar").compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});
