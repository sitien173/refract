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

it("renders single-worktree repository groups directly with details open, path, and N loaded count", () => {
  const jobs: JobSummary[] = [
    makeJob({ id: "job-1111111111", project_root: "/path/to/alpha", agent: "consult", session: "s1", created_at: "2026-11-08T11:03:00Z" }),
    makeJob({ id: "job-2222222222", project_root: "/path/to/beta", agent: "review", session: "s2", created_at: "2026-11-08T11:02:00Z" }),
    makeJob({ id: "job-3333333333", project_root: "/path/to/alpha", agent: "plan", session: "s3", created_at: "2026-11-08T11:01:00Z" }),
    makeJob({ id: "job-4444444444", project_root: null, agent: "code", session: "s4", created_at: "2026-11-08T11:00:00Z" }),
  ];

  const { container } = render(<JobList jobs={jobs} selectedId="job-1111111111" onSelect={vi.fn()} />);

  const details = container.querySelectorAll("details");
  expect(details).toHaveLength(3);
  for (const el of details) {
    expect(el).toHaveAttribute("open");
  }

  const summaries = container.querySelectorAll("summary");
  expect(summaries).toHaveLength(3);
  expect(summaries[0]).toHaveTextContent("alpha");
  expect(summaries[0]).toHaveTextContent("/path/to/alpha");
  expect(summaries[0]).toHaveTextContent(/2 loaded$/);
  expect(within(summaries[0]).getByText("alpha")).toHaveClass("min-w-0", "truncate");
  expect(summaries[0].querySelector('span[title^="/"]')).toHaveAttribute("title", "/path/to/alpha");
  expect(summaries[0].querySelector('span[title^="/"]')).toHaveClass("min-w-0", "truncate");

  expect(summaries[1]).toHaveTextContent("beta");
  expect(summaries[1]).toHaveTextContent("/path/to/beta");
  expect(summaries[1]).toHaveTextContent(/1 loaded$/);
  expect(summaries[1].querySelector('span[title^="/"]')).toHaveAttribute("title", "/path/to/beta");

  expect(summaries[2]).toHaveTextContent("No project");
  expect(summaries[2]).toHaveTextContent(/1 loaded$/);

  // Rows sit inside the right groups
  const group0Buttons = within(details[0]).getAllByRole("button");
  expect(group0Buttons).toHaveLength(2);
  expect(group0Buttons[0]).toHaveTextContent("consult · job-1111");
  expect(group0Buttons[0]).toHaveAttribute("aria-current", "page");
  expect(group0Buttons[1]).toHaveTextContent("plan · job-3333");
  expect(group0Buttons[1]).not.toHaveAttribute("aria-current");

  const group1Buttons = within(details[1]).getAllByRole("button");
  expect(group1Buttons).toHaveLength(1);
  expect(group1Buttons[0]).toHaveTextContent("review · job-2222");
  expect(group1Buttons[0]).not.toHaveAttribute("aria-current");

  const group2Buttons = within(details[2]).getAllByRole("button");
  expect(group2Buttons).toHaveLength(1);
  expect(group2Buttons[0]).toHaveTextContent("code · job-4444");
  expect(group2Buttons[0]).not.toHaveAttribute("aria-current");
});

it("renders worktree sub-groups labeled by branch with main first and removed worktrees last and collapsed", () => {
  const jobs: JobSummary[] = [
    makeJob({
      id: "j-wt-gone",
      project_id: "p-gone",
      project_root: "/work/refract/.claude/worktrees/old-wt",
      repo_root: "/work/refract",
      branch: "",
      removed: true,
      agent: "consult",
      session: "gone-ses",
      created_at: "2026-12-08T10:05:00Z",
    }),
    makeJob({
      id: "j-wt-feat",
      project_id: "p-feat",
      project_root: "/work/refract/.claude/worktrees/feat",
      repo_root: "/work/refract",
      branch: "feat/grouping",
      removed: false,
      agent: "worker-implement",
      session: "feat-ses",
      created_at: "2026-12-08T10:04:00Z",
    }),
    makeJob({
      id: "j-main",
      project_id: "p-main",
      project_root: "/work/refract",
      repo_root: "/work/refract",
      branch: "main",
      removed: false,
      agent: "code-review",
      session: "main-ses",
      created_at: "2026-12-08T10:01:00Z",
    }),
    makeJob({
      id: "j-orphan",
      project_id: "p-orphan",
      project_root: "/tmp/orphan-wt",
      repo_root: "Removed worktrees",
      branch: "",
      removed: true,
      agent: "general",
      session: "orphan-ses",
      created_at: "2026-12-08T10:06:00Z",
    }),
  ];

  const { container } = render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} />);

  const topDetails = container.querySelectorAll<HTMLDetailsElement>("nav > details");
  expect(topDetails).toHaveLength(2);

  // Active repo group is first and open
  expect(topDetails[0]).toHaveAttribute("open");
  const repoSummary = topDetails[0].querySelector(":scope > summary");
  expect(repoSummary).toHaveTextContent("refract");
  expect(repoSummary).toHaveTextContent("/work/refract");
  expect(repoSummary).toHaveTextContent(/3 loaded$/);

  // Nested worktree sub-groups: main first (open), feat/grouping second (open), old-wt last (closed with "Removed" label)
  const subDetails = topDetails[0].querySelectorAll<HTMLDetailsElement>(":scope > div > details");
  expect(subDetails).toHaveLength(3);
  expect(subDetails[0]).toHaveAttribute("open");
  expect(subDetails[0].querySelector("summary")).toHaveTextContent("main");
  expect(subDetails[0].querySelector("summary")).toHaveTextContent(/1 loaded$/);
  expect(within(subDetails[0]).getByRole("button", { name: /j-main/ })).toBeInTheDocument();

  expect(subDetails[1]).toHaveAttribute("open");
  expect(subDetails[1].querySelector("summary")).toHaveTextContent("feat/grouping");
  expect(subDetails[1].querySelector("summary")).toHaveTextContent(/1 loaded$/);
  expect(within(subDetails[1]).getByRole("button", { name: /j-wt-fea/ })).toBeInTheDocument();

  expect(subDetails[2]).not.toHaveAttribute("open");
  const removedSummary = subDetails[2].querySelector("summary");
  expect(removedSummary).toHaveTextContent("old-wt");
  expect(removedSummary).toHaveTextContent("Removed");
  expect(removedSummary).toHaveTextContent(/1 loaded$/);

  // Sentinel Removed worktrees group is last and starts closed
  expect(topDetails[1]).not.toHaveAttribute("open");
  expect(topDetails[1].querySelector(":scope > summary")).toHaveTextContent("Removed worktrees");
  expect(topDetails[1].querySelector(":scope > summary")).toHaveTextContent(/1 loaded$/);
});

it("renders a two-line 52 px row with the title, relative time, agent, and target, without session, reasoning, or ID", () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(new Date("2026-11-08T12:00:00Z"));
    const onSelect = vi.fn();
    const job = makeJob({
      id: "abcdef1234567890",
      title: "refract · Phase 2: Add the parser",
      agent: "consult",
      session: "ses-42",
      target: "backend-1",
      effective_reasoning: "high",
      state: "running",
      updated_at: "2026-11-08T11:55:00Z",
    });

    const { container } = render(<JobList jobs={[job]} selectedId={job.id} onSelect={onSelect} />);

    const button = screen.getByRole("button", { name: /^refract · Phase 2: Add the parser\s+5 minutes ago/i });
    expect(button).toBeInTheDocument();
    expect(button).toHaveAttribute("aria-current", "page");
    expect(button).toHaveClass("h-[52px]");
    expect(button).toHaveTextContent("consult · backend-1");
    for (const gone of ["high", "ses-42", "abcdef12"]) expect(button).not.toHaveTextContent(gone);
    expect(within(button).getByText("refract · Phase 2: Add the parser")).toHaveAttribute("title", "refract · Phase 2: Add the parser");
    expect(button).toHaveAccessibleName(/running/);
    expect(button).toHaveAccessibleName(/5 minutes ago/);

    // Must not display the full UUID / job id
    expect(container).not.toHaveTextContent("abcdef1234567890");

    fireEvent.click(button);
    expect(onSelect).toHaveBeenCalledWith("abcdef1234567890");
  } finally {
    vi.useRealTimers();
  }
});

it("marks a succeeded job with a dot and screen-reader text, not a text badge", () => {
  const job = makeJob({
    id: "j-null-session",
    agent: "consult",
    session: null,
    state: "succeeded",
  });
  render(<JobList jobs={[job]} selectedId={null} onSelect={vi.fn()} />);
  const button = screen.getByRole("button", { name: /^consult · j-null-s\s+succeeded/ });
  expect(within(button).getByText("succeeded")).toHaveClass("sr-only");
  expect(button.querySelector("[data-state-tone] .bg-success, .bg-success")).not.toBeNull();
  expect(button).not.toHaveAttribute("aria-current");
});

it("renders themed state badges with text for every state but succeeded", () => {
  const cases = [
    { state: "failed", expectedClass: "text-destructive" },
    { state: "queued", expectedClass: "text-warning" },
    { state: "interrupted", expectedClass: "text-warning" },
    { state: "running", expectedClass: "text-primary" },
    { state: "cancelled", expectedClass: "text-muted-foreground" },
  ] as const;

  const jobs = cases.map((entry, index) =>
    makeJob({
      id: `job-state-${index}`,
      session: `s-${entry.state}`,
      state: entry.state,
    }),
  );

  render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} />);

  for (const { state, expectedClass } of cases) {
    // The IDs share their first 8 characters, so the unique sessions tell the titles apart.
    const button = screen.getByRole("button", { name: new RegExp(`^consult · job-stat · session s-${state}\\s`) });
    const badge = within(button).getByText(state).closest("span[data-state-tone]");
    expect(badge).not.toBeNull();
    expect(badge).toHaveClass(expectedClass);
  }
});

it("shows failure_kind inside failed rows only and omits it on non-failed rows", () => {
  vi.useFakeTimers();
  try {
    vi.setSystemTime(new Date("2026-11-08T12:00:00Z"));
    const jobs: JobSummary[] = [
      makeJob({ id: "job-failed-1", session: "fail-1", state: "failed", failure_kind: "rate_limit", updated_at: "2026-11-08T11:50:00Z" }),
      makeJob({ id: "job-failed-2", session: "fail-2", state: "failed", failure_kind: null, updated_at: "2026-11-08T11:45:00Z" }),
      makeJob({ id: "job-ok-1", session: "ok-1", state: "succeeded", failure_kind: "stale_error", updated_at: "2026-11-08T11:40:00Z" }),
    ];

    render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} />);

    const failedWithKind = screen.getByRole("button", { name: /^consult · job-fail · session fail-1\s/ });
    expect(failedWithKind).toHaveTextContent("10 minutes ago");
    expect(failedWithKind).toHaveTextContent("rate_limit");
    expect(failedWithKind).toHaveAccessibleName(/rate_limit/);

    const failedWithoutKind = screen.getByRole("button", { name: /^consult · job-fail · session fail-2\s/ });
    expect(failedWithoutKind).toHaveTextContent("15 minutes ago");
    expect(failedWithoutKind).not.toHaveTextContent("null");

    const okJob = screen.getByRole("button", { name: /^consult · job-ok-1\s+succeeded/ });
    expect(okJob).not.toHaveTextContent("stale_error");
  } finally {
    vi.useRealTimers();
  }
});

it("opens a removed worktree group when it contains the selected job and preserves user toggles on rerender", () => {
  const jobs: JobSummary[] = [
    makeJob({
      id: "j-gone",
      project_id: "p-gone",
      project_root: "/work/refract/.claude/worktrees/old-wt",
      repo_root: "/work/refract",
      branch: "",
      removed: true,
      session: "gone-ses",
      created_at: "2026-12-08T10:02:00Z",
    }),
    makeJob({
      id: "j-main",
      project_id: "p-main",
      project_root: "/work/refract",
      repo_root: "/work/refract",
      branch: "main",
      removed: false,
      session: "main-ses",
      created_at: "2026-12-08T10:01:00Z",
    }),
  ];

  // Deep link / reload directly to the job inside the removed worktree opens that sub-group.
  const { container, rerender } = render(<JobList jobs={jobs} selectedId="j-gone" onSelect={vi.fn()} />);
  const subDetails = container.querySelectorAll<HTMLDetailsElement>("nav > details > div > details");
  expect(subDetails).toHaveLength(2);
  expect(subDetails[1]).toHaveAttribute("open");
  const selectedButton = within(subDetails[1]).getByRole("button", { name: /j-gone/ });
  expect(selectedButton).toBeVisible();
  expect(selectedButton).toHaveAttribute("aria-current", "page");

  // Switching selection away does not force the already-open group closed.
  rerender(<JobList jobs={jobs} selectedId="j-main" onSelect={vi.fn()} />);
  expect(subDetails[1]).toHaveAttribute("open");
});

it("opens an all-removed repository group and sentinel group when they contain the selected job and keeps user-opened groups open", () => {
  const jobs: JobSummary[] = [
    makeJob({
      id: "j-all-removed",
      project_id: "p-removed-repo",
      project_root: "/work/deleted-repo",
      repo_root: "/work/deleted-repo",
      branch: "",
      removed: true,
      session: "deleted-repo-ses",
      created_at: "2026-12-08T10:03:00Z",
    }),
    makeJob({
      id: "j-orphan",
      project_id: "p-orphan",
      project_root: "/tmp/orphan-wt",
      repo_root: "Removed worktrees",
      branch: "",
      removed: true,
      session: "orphan-ses",
      created_at: "2026-12-08T10:02:00Z",
    }),
  ];

  // Selecting a job inside a standalone all-removed repository opens that repository group.
  const { container, rerender } = render(<JobList jobs={jobs} selectedId="j-all-removed" onSelect={vi.fn()} />);
  const topDetails = container.querySelectorAll<HTMLDetailsElement>("nav > details");
  expect(topDetails).toHaveLength(2);
  expect(topDetails[0]).toHaveAttribute("open");
  expect(within(topDetails[0]).getByRole("button", { name: /j-all-re/ })).toBeVisible();
  expect(topDetails[1]).not.toHaveAttribute("open");

  // Selecting a job inside the Removed worktrees sentinel opens both the sentinel and its worktree sub-group.
  rerender(<JobList jobs={jobs} selectedId="j-orphan" onSelect={vi.fn()} />);
  expect(topDetails[1]).toHaveAttribute("open");
  const orphanSub = topDetails[1].querySelector<HTMLDetailsElement>(":scope > div > details");
  expect(orphanSub).toHaveAttribute("open");
  expect(within(topDetails[1]).getByRole("button", { name: /j-orphan/ })).toBeVisible();

  // A user-opened group stays open across rerenders when nothing inside it is selected.
  const secondRender = render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} />);
  const closedRepo = secondRender.container.querySelectorAll<HTMLDetailsElement>("nav > details")[0];
  expect(closedRepo).not.toHaveAttribute("open");
  closedRepo.open = true;
  secondRender.rerender(<JobList jobs={[...jobs]} selectedId={null} onSelect={vi.fn()} />);
  expect(closedRepo).toHaveAttribute("open");
});

it("lets the repository path take the remaining width and exposes the full repository name as a title", () => {
  const root = "/path/to/a-very-long-repository-directory/with/many/nested/folders/alpha";
  const { container } = render(<JobList jobs={[makeJob({ id: "job-1111111111", project_root: root })]} selectedId={null} onSelect={vi.fn()} />);
  const summary = container.querySelector("summary") as HTMLElement;
  expect(within(summary).getByText("alpha")).toHaveAttribute("title", "alpha");
  expect(summary.querySelector('span[title^="/"]')).toHaveClass("min-w-0", "flex-1", "truncate");
  expect(summary).toHaveTextContent(/1 loaded$/);
});

it("tells apart loaded jobs that share a title by session, else by short ID", () => {
  const jobs: JobSummary[] = [
    makeJob({ id: "aaaaaaaa-1", title: "Review the parser", session: "s1" }),
    makeJob({ id: "bbbbbbbb-2", title: "Review the parser", session: "s2" }),
    makeJob({ id: "cccccccc-3", title: "Fix the build", session: "same", project_root: "/path/to/other" }),
    makeJob({ id: "dddddddd-4", title: "Fix the build", session: "same" }),
    makeJob({ id: "eeeeeeee-5", title: "Unique title", session: "s9" }),
  ];
  render(<JobList jobs={jobs} selectedId={null} onSelect={vi.fn()} />);
  expect(screen.getByRole("button", { name: /^Review the parser · session s1\s/ })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /^Review the parser · session s2\s/ })).toBeInTheDocument();
  // The suffix is outside the truncated title, so a long title cannot hide it.
  const suffix = screen.getByText("· session s1");
  expect(suffix).toHaveClass("shrink-0");
  expect(suffix.closest(".flex-1")).toBeNull();
  // Same title and same session across groups: the short ID decides.
  expect(screen.getByRole("button", { name: /^Fix the build · cccccccc\s/ })).not.toHaveTextContent("session same");
  expect(screen.getByRole("button", { name: /^Fix the build · dddddddd\s/ })).toBeInTheDocument();
  const unique = screen.getByRole("button", { name: /^Unique title\s/ });
  expect(unique).toHaveTextContent("consult · local");
  expect(unique).not.toHaveTextContent("eeeeeeee");
});

it("uses text no smaller than text-xs for badges and labels", () => {
  const { container } = render(
    <JobList jobs={[makeJob({ id: "j-old", project_root: "/work/r/.claude/worktrees/old", repo_root: "/work/r", removed: true })]} selectedId={null} onSelect={vi.fn()} />,
  );
  expect(container.innerHTML).not.toMatch(/text-\[(?:10|11)px\]/);
  expect(within(screen.getByRole("button")).getByText("running").closest("span[data-state-tone]")).toHaveClass("text-xs");
});
