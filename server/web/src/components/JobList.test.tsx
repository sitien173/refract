import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { JobSummary } from "../api";
import { JobList } from "./JobList";

const makeJob = (overrides: Partial<JobSummary>): JobSummary => ({
  id: "job-1234567890",
  state: "running",
  project_id: "p1",
  project_root: "/path/to/project-alpha",
  agent: "consult",
  profile: "default",
  target: "local",
  session: "ses-1",
  from_job: "",
  failure_kind: null,
  created_at: "2026-11-08T11:00:00Z",
  updated_at: "2026-11-08T11:55:00Z",
  ...overrides,
});

it("shows loading and fetch errors without claiming the list is empty", () => {
  const { rerender } = render(<JobList jobs={[]} selectedId={null} onSelect={vi.fn()} loading />);
  expect(screen.getByRole("status")).toHaveTextContent("Loading jobs");
  expect(screen.queryByText("No jobs found.")).not.toBeInTheDocument();
  rerender(<JobList jobs={[]} selectedId={null} onSelect={vi.fn()} error="offline" />);
  expect(screen.getByRole("alert")).toHaveTextContent("offline");
  expect(screen.queryByText("No jobs found.")).not.toBeInTheDocument();
});

it("renders project groups with details open, summary name, path, and count", () => {
  const jobs: JobSummary[] = [
    makeJob({ id: "job-1111111111", project_root: "/path/to/alpha", agent: "consult", session: "s1" }),
    makeJob({ id: "job-2222222222", project_root: "/path/to/beta", agent: "review", session: "s2" }),
    makeJob({ id: "job-3333333333", project_root: "/path/to/alpha", agent: "plan", session: "s3" }),
    makeJob({ id: "job-4444444444", project_root: null, agent: "code", session: "s4" }),
  ];

  const { container } = render(<JobList jobs={jobs} selectedId="job-1111111111" onSelect={vi.fn()} />);

  const details = container.querySelectorAll("details");
  expect(details).toHaveLength(3);
  for (const el of details) {
    expect(el).toHaveAttribute("open");
    expect(el).toHaveClass("group");
  }

  const summaries = container.querySelectorAll("summary");
  expect(summaries).toHaveLength(3);
  expect(summaries[0]).toHaveTextContent("alpha");
  expect(summaries[0]).toHaveTextContent("/path/to/alpha");
  expect(summaries[0]).toHaveTextContent(/2 jobs$/);
  expect(summaries[0].querySelector("span[title]")).toHaveAttribute("title", "/path/to/alpha");

  expect(summaries[1]).toHaveTextContent("beta");
  expect(summaries[1]).toHaveTextContent("/path/to/beta");
  expect(summaries[1]).toHaveTextContent(/1 job$/);
  expect(summaries[1].querySelector("span[title]")).toHaveAttribute("title", "/path/to/beta");

  expect(summaries[2]).toHaveTextContent("No project");
  expect(summaries[2]).toHaveTextContent(/1 job$/);

  const group0Buttons = within(details[0]).getAllByRole("button");
  expect(group0Buttons).toHaveLength(2);
  expect(group0Buttons[0]).toHaveTextContent("consult · s1");
  expect(group0Buttons[0]).toHaveAttribute("aria-current", "page");
  expect(group0Buttons[1]).toHaveTextContent("plan · s3");
  expect(group0Buttons[1]).not.toHaveAttribute("aria-current");

  const group1Buttons = within(details[1]).getAllByRole("button");
  expect(group1Buttons).toHaveLength(1);
  expect(group1Buttons[0]).toHaveTextContent("review · s2");
  expect(group1Buttons[0]).not.toHaveAttribute("aria-current");

  const group2Buttons = within(details[2]).getAllByRole("button");
  expect(group2Buttons).toHaveLength(1);
  expect(group2Buttons[0]).toHaveTextContent("code · s4");
  expect(group2Buttons[0]).not.toHaveAttribute("aria-current");
});

it("renders 28 px rows with 13 px minimum text, divider borders, title, meta, and state without full job ID", () => {
  const onSelect = vi.fn();
  const job = makeJob({
    id: "abcdef1234567890",
    agent: "consult",
    session: "ses-42",
    target: "backend-1",
    state: "running",
  });

  const { container } = render(<JobList jobs={[job]} selectedId={job.id} onSelect={onSelect} />);

  const button = screen.getByRole("button", { name: /^consult · ses-42.*running/i });
  expect(button).toBeInTheDocument();
  expect(button).toHaveAttribute("aria-current", "page");
  expect(button).toHaveClass("h-7", "text-[0.8125rem]", "border-divider");
  expect(button.className).not.toMatch(/\btext-xs\b/);
  expect(button).toHaveTextContent("consult · ses-42");
  expect(button).toHaveTextContent("backend-1");
  expect(button).toHaveTextContent("abcdef12");
  expect(button).toHaveAccessibleName(/running/);

  // Must not display the full UUID / job id
  expect(container).not.toHaveTextContent("abcdef1234567890");

  fireEvent.click(button);
  expect(onSelect).toHaveBeenCalledWith("abcdef1234567890");
});

it("uses status tokens for every status dot placed next to its text label and no hard-coded hex colors", () => {
  const states = [
    ["running", "bg-status-running"],
    ["succeeded", "bg-status-succeeded"],
    ["failed", "bg-status-failed"],
    ["interrupted", "bg-status-warning"],
    ["queued", "bg-status-neutral"],
  ] as const;

  const jobs = states.map(([state], index) => makeJob({ id: `job-state-${index}`, session: `s-${state}`, state }));
  const { container } = render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} />);

  expect(container.innerHTML).not.toContain("#34c759");

  for (const [state, tokenClass] of states) {
    const button = screen.getByRole("button", { name: new RegExp(`consult · s-${state}.*${state}`) });
    const stateLabel = within(button).getByText(state);
    const dot = stateLabel.previousElementSibling;
    expect(dot).not.toBeNull();
    expect(dot).toHaveClass(tokenClass);
  }
});

it("renders agent only when session is null", () => {
  const job = makeJob({
    id: "j-null-session",
    agent: "consult",
    session: null,
    state: "succeeded",
  });
  render(<JobList jobs={[job]} selectedId={null} onSelect={vi.fn()} />);
  const button = screen.getByRole("button", { name: /^consult.*succeeded/ });
  expect(button).toBeInTheDocument();
  expect(button).toHaveTextContent("consult");
  expect(button).not.toHaveTextContent("consult ·");
  expect(button).not.toHaveAttribute("aria-current");
});

it("shows a visible Waiting text label with an icon for rows with a pending question", () => {
  const jobs = [
    makeJob({ id: "job-ask", session: "s-ask", state: "running", has_pending_question: true }),
    makeJob({ id: "job-plain", session: "s-plain", state: "running", has_pending_question: false }),
    makeJob({ id: "job-legacy", session: "s-legacy", state: "queued" }),
  ];

  render(<JobList jobs={jobs} selectedId="job-ask" onSelect={vi.fn()} />);

  const askButton = screen.getByRole("button", { name: /consult · s-ask.*Waiting.*running/i });
  const waitingLabel = within(askButton).getByText("Waiting");
  expect(waitingLabel).toBeVisible();
  expect(waitingLabel.parentElement?.querySelector("svg")).not.toBeNull();
  expect(waitingLabel.parentElement).toHaveClass("text-[0.8125rem]");

  const plainButton = screen.getByRole("button", { name: /consult · s-plain/i });
  expect(within(plainButton).queryByText("Waiting")).not.toBeInTheDocument();

  const legacyButton = screen.getByRole("button", { name: /consult · s-legacy/i });
  expect(within(legacyButton).queryByText("Waiting")).not.toBeInTheDocument();
});

it("supports ungrouped flat rendering in input order with custom emptyText and navLabel", () => {
  const jobs = [
    makeJob({ id: "j-1", project_root: "/repo/a", session: "s1", state: "running", has_pending_question: true }),
    makeJob({ id: "j-2", project_root: "/repo/b", session: "s2", state: "running" }),
    makeJob({ id: "j-3", project_root: "/repo/a", session: "s3", state: "queued" }),
  ];

  const { container, rerender } = render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} grouped={false} navLabel="Live jobs" emptyText="No active jobs." />);
  expect(screen.getByRole("navigation", { name: "Live jobs" })).toBeInTheDocument();
  expect(container.querySelectorAll("details")).toHaveLength(0);
  const buttons = screen.getAllByRole("button");
  expect(buttons.map((el) => el.textContent)).toEqual([expect.stringContaining("s1"), expect.stringContaining("s2"), expect.stringContaining("s3")]);

  rerender(<JobList jobs={[]} selectedId={null} onSelect={vi.fn()} grouped={false} navLabel="Live jobs" emptyText="No active jobs." />);
  expect(screen.getByText("No active jobs.")).toBeInTheDocument();
});
