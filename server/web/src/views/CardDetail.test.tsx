import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CardDetailResponse } from "../api";
import { CardDetail } from "./CardDetail";

const mockCardDetail: CardDetailResponse = {
  card: {
    id: "card-12345678-abcd",
    project_id: "p1",
    project_root: "/home/user/project-alpha",
    title: "Implement coordinator kanban board",
    state: "in_review",
    body: "Line 1: Detailed description\nLine 2: With preserved breaks",
    job_ids: ["job-11112222-aaaa", "job-33334444-bbbb"],
    created_at: "2026-11-08T01:00:00Z",
    updated_at: "2026-11-08T02:00:00Z",
  },
  moves: [
    {
      from_state: "todo",
      to_state: "in_progress",
      note: "Started working on implementation",
      at: "2026-11-08T01:30:00Z",
    },
    {
      from_state: "in_progress",
      to_state: "in_review",
      note: "Ready for spec review",
      at: "2026-11-08T02:00:00Z",
    },
  ],
  jobs: [
    {
      id: "job-11112222-aaaa",
      agent: "consult",
      state: "succeeded",
      target: "gemini-flash",
      available: true,
    },
    {
      id: "job-33334444-bbbb",
      agent: "exec",
      state: "failed",
      target: "claude-haiku",
      available: false,
    },
  ],
  next_states: ["done", "in_progress", "cancelled"],
};

beforeEach(() => {
  vi.useFakeTimers({ now: new Date("2026-11-08T02:30:00Z") });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("CardDetail", () => {
  it("renders the empty prompt inside a focusable Card detail landmark when no card is selected", () => {
    const detailRef = createRef<HTMLElement>();
    render(<CardDetail empty landmark detailRef={detailRef} />);

    const region = screen.getByRole("region", { name: "Card detail" });
    expect(region).toBeInTheDocument();
    expect(region).toHaveAttribute("tabindex", "-1");
    expect(detailRef.current).toBe(region);
    expect(screen.getByText("Select a card to view its details.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /close/i })).not.toBeInTheDocument();
  });

  it("renders title, state label, project name, body, linked jobs, and timeline", () => {
    const onNavigate = vi.fn();
    render(<CardDetail detail={mockCardDetail} landmark onNavigate={onNavigate} />);

    expect(screen.getByRole("region", { name: "Card detail" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Implement coordinator kanban board" })).toBeInTheDocument();
    expect(screen.getByText("IN REVIEW")).toBeInTheDocument();
    expect(screen.getByText("project-alpha")).toBeInTheDocument();

    const bodyEl = screen.getByText(/Line 1: Detailed description\nLine 2: With preserved breaks/, { normalizer: (s) => s });
    expect(bodyEl).toBeInTheDocument();
    expect(bodyEl.className).toContain("whitespace-pre-wrap");

    const jobLink = screen.getByRole("link", { name: /consult/ });
    expect(jobLink).toHaveAttribute("href", "/dashboard/jobs/job-11112222-aaaa");
    expect(jobLink).toHaveTextContent("succeeded");
    expect(jobLink).toHaveTextContent("gemini-flash");
    expect(jobLink).toHaveTextContent("job-1111");

    const clickEvent = new MouseEvent("click", { bubbles: true, cancelable: true });
    jobLink.dispatchEvent(clickEvent);
    expect(clickEvent.defaultPrevented).toBe(true);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-11112222-aaaa");

    expect(screen.getByText("unavailable")).toBeInTheDocument();
    expect(screen.getByText("unavailable").closest("a")).toBeNull();

    expect(screen.getByText("Timeline")).toBeInTheDocument();
    expect(screen.getByText("Created")).toBeInTheDocument();
    expect(screen.getByText("Started working on implementation")).toBeInTheDocument();
    expect(screen.getByText("Ready for spec review")).toBeInTheDocument();
  });

  it("renders loading and error states", () => {
    const { rerender } = render(<CardDetail loading={true} landmark />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading card…");

    rerender(<CardDetail error={{ status: 500, message: "Backend failed" }} landmark />);
    expect(screen.getByRole("alert")).toHaveTextContent("Backend failed");

    rerender(<CardDetail error={{ status: 500 }} landmark />);
    expect(screen.getByRole("alert")).toHaveTextContent("Unable to load card.");
  });

  it("renders Close only when onClose is provided and calls it on click", () => {
    const onClose = vi.fn();
    const { rerender } = render(<CardDetail detail={mockCardDetail} />);
    expect(screen.queryByRole("button", { name: /close/i })).not.toBeInTheDocument();

    rerender(<CardDetail detail={mockCardDetail} onClose={onClose} />);
    fireEvent.click(screen.getByRole("button", { name: /close/i }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("renders Move to buttons for allowed next_states, disables while busy, and shows moveError", () => {
    const onMove = vi.fn();
    const { rerender } = render(<CardDetail detail={mockCardDetail} onMove={onMove} />);
    const section = screen.getByRole("region", { name: "Move card" });
    expect(Array.from(section.querySelectorAll("button")).map((b) => b.textContent)).toEqual(["DONE", "IN PROGRESS", "CANCELLED"]);

    fireEvent.click(screen.getByRole("button", { name: "DONE" }));
    expect(onMove).toHaveBeenCalledWith("done");

    rerender(<CardDetail detail={mockCardDetail} onMove={onMove} moveBusy moveError="cannot move from in_review to archived" />);
    expect(screen.getByRole("button", { name: "DONE" })).toBeDisabled();
    expect(screen.getByRole("alert")).toHaveTextContent("cannot move from in_review to archived");

    rerender(<CardDetail detail={{ ...mockCardDetail, next_states: [] }} onMove={onMove} moveError="card is already archived" />);
    expect(screen.queryByRole("region", { name: "Move card" })).toBeNull();
    expect(screen.getByRole("alert")).toHaveTextContent("card is already archived");
  });

  it("stays read-only without onMove or when no move is allowed", () => {
    const { unmount } = render(<CardDetail detail={mockCardDetail} />);
    expect(screen.queryByRole("region", { name: "Move card" })).toBeNull();
    unmount();
    render(<CardDetail detail={{ ...mockCardDetail, next_states: [] }} onMove={vi.fn()} />);
    expect(screen.queryByRole("region", { name: "Move card" })).toBeNull();
  });
});
