import { act, createEvent, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { type BoardSummary, type CoordinatorProgress, DashboardApiError, type Overview, type OverviewActiveJob, type OverviewFailureJob, type SessionAsk } from "../api";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { OverviewView, type OverviewViewProps } from "./OverviewView";

const SERVER_NOW = "2026-12-08T10:00:00Z";
const CLIENT_5M_AHEAD = Date.parse("2026-12-08T10:05:00Z");

function makeActiveJob(overrides: Partial<OverviewActiveJob> = {}): OverviewActiveJob {
  return {
    id: "job-run-1",
    state: "running",
    agent: "worker-implement",
    profile: "base",
    target: "codex-main",
    project_root: "/repo/app",
    created_at: "2026-12-08T09:50:00Z",
    started_at: "2026-12-08T09:55:00Z",
    attempt_seq: 1,
    attempt_started_at: "2026-12-08T09:55:00Z",
    timeout_s: 600,
    deadline_at: "2026-12-08T10:03:00Z",
    steps: { done: 2, total: 5, current: "Run tests" },
    pending_question: null,
    ...overrides,
  };
}

function makeOverview(overrides: Partial<Overview> = {}): Overview {
  return {
    now: SERVER_NOW,
    counts: { running: 1, queued: 1 },
    active: [
      makeActiveJob(),
      makeActiveJob({
        id: "job-queue-2",
        state: "queued",
        agent: "code-review",
        target: "",
        started_at: null,
        attempt_seq: null,
        attempt_started_at: null,
        timeout_s: 0,
        deadline_at: null,
        steps: null,
      }),
    ],
    recent_failures: {
      since: "2026-12-07T10:00:00Z",
      count: 0,
      jobs: [],
    },
    ...overrides,
  };
}

const NO_SESSION_ASKS = () => Promise.resolve({ items: [] });

function makeSessionAsk(overrides: Partial<SessionAsk> = {}): SessionAsk {
  return {
    id: "ask-1",
    kind: "question",
    session_id: "sess-1",
    cwd: "/repo/app",
    questions: [
      {
        question: "Which environment?",
        header: "Env",
        options: [
          { label: "staging", description: "Safe" },
          { label: "prod", description: "Live" },
        ],
        multiSelect: false,
      },
    ],
    message: "",
    created_at: "2026-12-08T09:59:00Z",
    deadline_at: "2026-12-08T10:09:00Z",
    ...overrides,
  };
}

const BOARD_AT = "2026-12-08T09:00:00Z";

const BOARDS: BoardSummary[] = [
  { id: "b2", project: "/work/web", slug: "redesign", status: "active", current_phase: 2, updated_at: BOARD_AT },
  { id: "b1", project: "/work/api", slug: "swarm", status: "done", current_phase: null, updated_at: BOARD_AT },
  { id: "b3", project: "/work/api", slug: "audit", status: "active", current_phase: 1, updated_at: BOARD_AT },
];

function renderOverview(overrides: Partial<OverviewViewProps> = {}, queryClient = createTestQueryClient()) {
  const onNavigate = vi.fn();
  const props: OverviewViewProps = {
    overview: makeOverview(),
    overviewFetchedAt: CLIENT_5M_AHEAD,
    overviewLoading: false,
    overviewError: null,
    boards: BOARDS,
    onNavigate,
    nowMs: CLIENT_5M_AHEAD,
    loadSessionAsks: NO_SESSION_ASKS,
    ...overrides,
  };
  return { onNavigate, queryClient, ...render(<OverviewView {...props} />, { wrapper: createQueryWrapper(queryClient) }) };
}

/** The Needs attention list item that shows `text` in one of its elements. */
function attentionItem(container: HTMLElement, text: string): HTMLElement {
  const item = within(container).getByText(text).closest("li");
  if (!item) throw new Error(`no list item shows ${text}`);
  return item;
}

describe("OverviewView", () => {
  it("renders the Overview heading, the Now running and Needs attention cards in one grid, and the Boards section", () => {
    renderOverview();

    const main = screen.getByRole("main");
    const headings = within(main).getAllByRole("heading");
    expect(headings[0]).toHaveProperty("tagName", "H1");
    expect(headings[0]).toHaveTextContent("Overview");
    expect(headings.filter((h) => h.tagName === "H2").map((h) => h.textContent)).toEqual(["Now running", "Needs attention", "Boards"]);
    expect(headings.filter((h) => h.tagName === "H3").map((h) => h.textContent)).toEqual(["/work/api", "/work/web"]);

    const nowRunning = screen.getByRole("region", { name: "Now running" });
    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    const boards = screen.getByRole("region", { name: "Boards" });
    expect(nowRunning.parentElement).toBe(needsAttention.parentElement);
    expect(nowRunning.parentElement).toHaveClass("grid", "grid-cols-1", "gap-6", "lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]");
    expect(boards.parentElement).toBe(main);
    expect(nowRunning.parentElement?.parentElement).toBe(main);
    expect(nowRunning.compareDocumentPosition(boards) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // Live data containers have no CSS animation classes.
    expect(main.querySelector("[class*='animate-']")).toBeNull();
  });

  it("renders no status tiles, stat panels, Quotas, Jobs, Tokens, Failover, Sessions, or Targets rows and no time range picker", () => {
    renderOverview();

    for (const name of ["Status summary", "Status", "Quotas", "Jobs", "Tokens", "Failover", "Sessions", "Targets", "Provider quotas"]) {
      expect(screen.queryByRole("region", { name })).not.toBeInTheDocument();
    }
    expect(screen.queryByRole("group", { name: "Time range" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Refresh quotas" })).not.toBeInTheDocument();
    expect(screen.queryByRole("status", { name: "Stats range" })).not.toBeInTheDocument();
    expect(
      within(screen.getByRole("main"))
        .getAllByRole("region")
        .map((region) => region.getAttribute("aria-labelledby") ?? region.getAttribute("aria-label")),
    ).toEqual(["Summary", "now-running-heading", "needs-attention-heading", "boards-heading", "board-project-0", "board-project-1"]);
  });

  it("shows the active jobs table using the server clock offset and links to each job", () => {
    const { onNavigate } = renderOverview();

    // The client is 5m ahead, and the server deadline is 3m away, so 3m 00s is left and the job is not near timeout.
    const nowRunning = screen.getByRole("region", { name: "Now running" });
    const rows = within(nowRunning).getAllByRole("row");
    expect(rows).toHaveLength(3); // header + 2 active jobs
    const runningRow = rows[1];
    const runningLink = within(runningRow).getByRole("link", { name: /job-run-1/ });
    expect(runningLink).toHaveAttribute("href", "/dashboard/jobs/job-run-1");
    expect(runningRow).toHaveTextContent("worker-implement");
    expect(runningRow).toHaveTextContent("codex-main");
    expect(runningRow).toHaveTextContent("default");
    expect(runningRow).toHaveTextContent("5m 00s");
    expect(runningRow).toHaveTextContent("2/5");
    expect(runningRow).toHaveTextContent("Run tests");
    expect(runningRow).toHaveTextContent("3m 00s");
    expect(runningRow).not.toHaveTextContent("Near timeout");

    // A queued job with timeout_s 0 and a null deadline shows no time left and no near-timeout flag.
    const queuedRow = rows[2];
    expect(within(queuedRow).getByRole("link", { name: /job-queue-2/ })).toHaveAttribute("href", "/dashboard/jobs/job-queue-2");
    expect(within(queuedRow).getByText("Queued")).toBeInTheDocument();
    expect(queuedRow).not.toHaveTextContent("Near timeout");

    expect(within(nowRunning).getByRole("link", { name: "View console" })).toHaveAttribute("href", "/dashboard/jobs?state=running");

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    expect(within(needsAttention).getByText("Nothing needs you.")).toBeInTheDocument();

    // Clicking a link invokes onNavigate in-app; Ctrl+click lets the browser handle navigation.
    fireEvent.click(runningLink);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-run-1");

    onNavigate.mockClear();
    let defaultPreventedOnCtrl: boolean | null = null;
    const stopNav = (e: Event) => {
      defaultPreventedOnCtrl = e.defaultPrevented;
      e.preventDefault();
    };
    document.addEventListener("click", stopNav, { once: true });
    fireEvent(runningLink, createEvent.click(runningLink, { button: 0, ctrlKey: true }));
    expect(defaultPreventedOnCtrl).toBe(false);
    expect(onNavigate).not.toHaveBeenCalled();
  });

  describe("Boards section", () => {
    it("lists every board grouped by project with links to the board page", () => {
      const { onNavigate } = renderOverview();

      const boards = screen.getByRole("region", { name: "Boards" });
      expect(within(boards).getByRole("heading", { level: 2, name: "Boards" })).toBeInTheDocument();
      const projects = within(boards).getAllByRole("region");
      expect(projects.map((project) => within(project).getByRole("heading", { level: 3 }).textContent)).toEqual(["/work/api", "/work/web"]);
      expect(
        within(projects[0])
          .getAllByRole("link")
          .map((link) => [link.textContent, link.getAttribute("href")]),
      ).toEqual([
        ["audit", "/dashboard/boards/b3"],
        ["Open board audit", "/dashboard/boards/b3"],
        ["swarm", "/dashboard/boards/b1"],
        ["Open board swarm", "/dashboard/boards/b1"],
      ]);
      expect(within(projects[1]).getByRole("link", { name: "redesign" })).toHaveAttribute("href", "/dashboard/boards/b2");
      expect(within(projects[1]).getByRole("link", { name: "Open board redesign" })).toHaveAttribute("href", "/dashboard/boards/b2");
      expect(within(projects[1]).getByText("Phase 2")).toBeInTheDocument();
      expect(within(projects[0]).getByText("No current phase")).toBeInTheDocument();
      expect(within(boards).getByText("Done")).toBeInTheDocument();

      fireEvent.click(within(boards).getByRole("link", { name: "redesign" }));
      expect(onNavigate).toHaveBeenCalledWith("/dashboard/boards/b2");
    });

    it("shows an empty message, a loading message, and an error without hiding the cards", () => {
      const { rerender } = renderOverview({ boards: [] });
      expect(screen.getByText("No boards yet. A plan run creates one.")).toBeInTheDocument();

      const props: OverviewViewProps = {
        overview: makeOverview(),
        overviewFetchedAt: CLIENT_5M_AHEAD,
        overviewLoading: false,
        overviewError: null,
        boards: null,
        boardsLoading: true,
        onNavigate: vi.fn(),
        nowMs: CLIENT_5M_AHEAD,
        loadSessionAsks: NO_SESSION_ASKS,
      };
      rerender(<OverviewView {...props} />);
      expect(screen.getByText("Loading boards")).toBeInTheDocument();

      rerender(<OverviewView {...props} boardsLoading={false} boardsError="Boards failed" />);
      expect(within(screen.getByRole("region", { name: "Boards" })).getByRole("alert")).toHaveTextContent("Boards failed");
      expect(screen.getByRole("link", { name: /job-run-1/ })).toBeInTheDocument();
    });
  });

  it("lists pending questions and near-timeout jobs in Needs attention with links to /dashboard/jobs/<id>", () => {
    const { onNavigate } = renderOverview({
      overview: makeOverview({
        counts: { running: 2, queued: 0 },
        active: [
          makeActiveJob({
            id: "job-ask",
            pending_question: { question_id: "q-1", text: "Deploy to staging?" },
            timeout_s: 600,
            deadline_at: "2026-12-08T10:05:00Z", // 50% left
          }),
          makeActiveJob({
            id: "job-tight",
            agent: "code-review",
            timeout_s: 300,
            deadline_at: "2026-12-08T10:01:00Z", // exact 20% left on server clock
          }),
        ],
      }),
    });

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    const question = attentionItem(needsAttention, "Deploy to staging?");
    const questionLink = within(question).getByRole("link", { name: "Details for job job-ask" });
    expect(questionLink).toHaveAttribute("href", "/dashboard/jobs/job-ask");
    expect(question).toHaveTextContent("Pending question");
    expect(question).toHaveTextContent("worker-implement");
    expect(question).toHaveTextContent("Started 5 minutes ago");

    const timeout = attentionItem(needsAttention, "job-tight");
    expect(within(timeout).getByRole("link", { name: "Details for job job-tight" })).toHaveAttribute("href", "/dashboard/jobs/job-tight");
    expect(timeout).toHaveTextContent("Near timeout");
    expect(timeout).toHaveTextContent("code-review");
    expect(timeout).toHaveTextContent("1m 00s left");
    expect(timeout).toHaveTextContent("Started 5 minutes ago");

    fireEvent.click(questionLink);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-ask");
  });

  it("links recent failures to /dashboard/jobs?state=failed and /dashboard/jobs/<id> in Needs attention", () => {
    const { onNavigate } = renderOverview({
      overview: makeOverview({
        recent_failures: {
          since: "2026-12-07T10:00:00Z",
          count: 12,
          jobs: [
            {
              id: "job-fail-1",
              agent: "worker-implement",
              target: "codex-main",
              failure_kind: "timeout",
              finished_at: "2026-12-08T09:45:00Z",
            },
          ],
        },
      }),
    });

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    const allFailuresLink = within(needsAttention).getByRole("link", { name: /12 failed in last 24h/i });
    expect(allFailuresLink).toHaveAttribute("href", "/dashboard/jobs?state=failed");

    const failure = attentionItem(needsAttention, "job-fail-1");
    const failJobLink = within(failure).getByRole("link", { name: "Details for job job-fail-1" });
    expect(failJobLink).toHaveAttribute("href", "/dashboard/jobs/job-fail-1");
    expect(failure).toHaveTextContent("Failed");
    expect(failure).toHaveTextContent("Cause: timeout");
    expect(failure).toHaveTextContent("Finished 15 minutes ago");
    expect(within(failure).queryByRole("button")).toBeNull();
    expect(failure).not.toHaveTextContent(/retry/i);

    fireEvent.click(allFailuresLink);
    expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=failed");
  });

  it("groups Needs attention items by project and shows when each question closes", async () => {
    renderOverview({
      loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk({ cwd: "/repo/app/server", deadline_at: "2026-12-08T10:08:12Z" })] }),
      overview: makeOverview({
        counts: { running: 2, queued: 0 },
        active: [
          makeActiveJob({
            id: "job-ask",
            project_root: "/repo/app-wt",
            repo_root: "/repo/app",
            pending_question: { question_id: "q-1", text: "Deploy to staging?", expires_at: "2026-12-08T10:02:30Z" },
            timeout_s: 3600,
            deadline_at: "2026-12-08T10:50:00Z",
          }),
          makeActiveJob({
            id: "job-other",
            project_root: "/repo/site",
            repo_root: "/repo/site",
            pending_question: { question_id: "q-2", text: "Pick a color?", expires_at: null },
            timeout_s: 3600,
            deadline_at: "2026-12-08T10:50:00Z",
          }),
        ],
        recent_failures: {
          since: "2026-12-07T10:00:00Z",
          count: 2,
          jobs: [
            {
              id: "job-fail-app",
              agent: "worker",
              target: "codex",
              failure_kind: "timeout",
              finished_at: "2026-12-08T09:45:00Z",
              project_root: "/repo/app",
              repo_root: "/repo/app",
            },
            { id: "job-fail-gone", agent: "worker", target: "codex", failure_kind: "error", finished_at: "2026-12-08T09:40:00Z", project_root: null, repo_root: null },
          ],
        },
      }),
    });

    const needsAttention = screen.getByRole("region", { name: "Needs attention" });
    await within(needsAttention).findByRole("group", { name: /Which environment\?/ });
    expect(
      within(needsAttention)
        .getAllByRole("heading", { level: 3 })
        .map((h) => h.textContent),
    ).toEqual(["app3 items", "site1 items", "Other1 items"]);

    const app = within(needsAttention).getByRole("list", { name: "app items" });
    expect(within(app).getByRole("article")).toHaveTextContent("closes in 8m 12s");
    expect(attentionItem(app, "Deploy to staging?")).toHaveTextContent("closes in 2m 30s");
    expect(within(app).getByRole("link", { name: "Details for job job-fail-app" })).toBeInTheDocument();

    const site = within(needsAttention).getByRole("list", { name: "site items" });
    expect(attentionItem(site, "Pick a color?")).not.toHaveTextContent("closes in");
    expect(within(within(needsAttention).getByRole("list", { name: "Other items" })).getByRole("link", { name: "Details for job job-fail-gone" })).toBeInTheDocument();
  });

  it("shows closing when a question deadline has passed", () => {
    renderOverview({
      overview: makeOverview({
        active: [
          makeActiveJob({
            id: "job-ask",
            pending_question: { question_id: "q-1", text: "Late?", expires_at: "2026-12-08T09:59:00Z" },
            timeout_s: 3600,
            deadline_at: "2026-12-08T10:50:00Z",
          }),
        ],
      }),
    });
    expect(attentionItem(screen.getByRole("region", { name: "Needs attention" }), "Late?")).toHaveTextContent("closing");
  });

  it("renders plain-text empty states when idle and no boards exist", () => {
    renderOverview({
      overview: makeOverview({
        counts: { running: 0, queued: 0 },
        active: [],
        recent_failures: { since: "2026-12-07T10:00:00Z", count: 0, jobs: [] },
      }),
      boards: [],
    });

    expect(screen.getByText("No jobs are running.")).toBeInTheDocument();
    expect(screen.getByText("Nothing needs you.")).toBeInTheDocument();
    expect(screen.getByText("No boards yet. A plan run creates one.")).toBeInTheDocument();
  });

  it("renders loading states before initial data arrives", () => {
    renderOverview({ overview: null, overviewLoading: true, boards: null, boardsLoading: true });

    expect(screen.getByText("Loading active jobs…")).toBeInTheDocument();
    expect(screen.getByText("Loading attention items…")).toBeInTheDocument();
    expect(screen.getByText("Loading boards")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows an error callout on both cards when the first overview request fails, and Refresh failed while keeping last good data on later errors", () => {
    const { rerender } = renderOverview({ overview: null, overviewError: "Overview unreachable" });

    for (const name of ["Now running", "Needs attention"]) {
      const alert = within(screen.getByRole("region", { name })).getByRole("alert");
      expect(alert).toHaveTextContent("Overview unreachable");
      expect(alert).not.toHaveTextContent("Refresh failed");
    }
    // The Boards pane still shows its data.
    expect(screen.getByRole("link", { name: "swarm" })).toBeInTheDocument();

    rerender(
      <OverviewView
        overview={makeOverview()}
        overviewFetchedAt={CLIENT_5M_AHEAD}
        overviewLoading={false}
        overviewError="Overview timeout"
        boards={BOARDS}
        onNavigate={vi.fn()}
        nowMs={CLIENT_5M_AHEAD}
      />,
    );

    const nowRunning = screen.getByRole("region", { name: "Now running" });
    expect(within(nowRunning).getByRole("alert")).toHaveTextContent("Refresh failed: Overview timeout");
    expect(within(nowRunning).getByRole("link", { name: /job-run-1/ })).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Needs attention" })).getByRole("alert")).toHaveTextContent("Refresh failed: Overview timeout");
  });

  it("shows visible Running and Queued state text with decorative dots in the Now running table", () => {
    renderOverview();

    const nowRunning = screen.getByRole("region", { name: "Now running" });
    expect(within(nowRunning).getByRole("columnheader", { name: "State" })).toBeInTheDocument();

    const rows = within(nowRunning).getAllByRole("row");
    const runningRow = rows[1];
    const queuedRow = rows[2];

    const runningState = within(runningRow).getByText("Running");
    expect(runningState).toBeVisible();
    expect(runningState.previousElementSibling).toHaveAttribute("aria-hidden", "true");

    const queuedState = within(queuedRow).getByText("Queued");
    expect(queuedState).toBeVisible();
    expect(queuedState.previousElementSibling).toHaveAttribute("aria-hidden", "true");
  });

  describe("coordinator progress", () => {
    const snapshot = (overrides: Partial<CoordinatorProgress> = {}): CoordinatorProgress => ({
      repo_root: "/work/alpha",
      title: "Alpha rollout",
      steps: [
        { title: "Prep", status: "done" },
        { title: "Deploy", status: "in_progress" },
        { title: "Verify", status: "pending" },
      ],
      first_seen_at: "2026-12-08T09:55:00Z",
      updated_at: "2026-12-08T09:58:00Z",
      finished_at: null,
      branch: "feat/alpha",
      ...overrides,
    });

    const renderProgress = (coordinator_progress: CoordinatorProgress[], active: OverviewActiveJob[]) =>
      renderOverview({ overview: makeOverview({ coordinator_progress, active }) });

    const alphaJob = (overrides: Partial<OverviewActiveJob> = {}) => makeActiveJob({ project_root: "/work/alpha", ...overrides });

    const nowRunning = () => screen.getByRole("region", { name: "Now running" });

    it("has no Coordinator progress region and renders one group per snapshot inside Now running, in order, even with no matching job", () => {
      const { rerender } = renderProgress([], [makeActiveJob()]);
      expect(screen.queryByRole("region", { name: "Coordinator progress" })).not.toBeInTheDocument();
      expect(within(nowRunning()).queryByRole("article")).not.toBeInTheDocument();

      rerender(
        <OverviewView
          overview={makeOverview({
            coordinator_progress: [snapshot(), snapshot({ repo_root: "/work/beta", title: "Beta audit", branch: null, steps: [{ title: "Audit", status: "pending" }] })],
            active: [makeActiveJob({ project_root: "/elsewhere" })],
          })}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          boards={[]}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );

      expect(screen.queryByRole("region", { name: "Coordinator progress" })).not.toBeInTheDocument();
      const cards = within(nowRunning()).getAllByRole("article");
      expect(cards).toHaveLength(2);
      expect(cards[0]).toHaveTextContent("Alpha rollout");
      expect(within(cards[0]).getByTitle("/work/alpha")).toHaveTextContent("/work/alpha");
      expect(within(cards[0]).getByText("/work/")).toBeInTheDocument();
      expect(within(cards[0]).getByText("alpha")).toBeInTheDocument();
      expect(within(cards[0]).getByTestId("coordinator-branch")).toHaveTextContent("feat/alpha");
      expect(within(cards[0]).getByTestId("coordinator-elapsed")).toHaveTextContent("5m 00s");
      expect(within(cards[1]).getByTestId("coordinator-elapsed")).toHaveTextContent("5m 00s");
      expect(within(cards[1]).queryByTestId("coordinator-branch")).toBeNull();
      expect(cards[0]).toHaveTextContent("1 of 3 steps done");
      expect(within(cards[0]).getByRole("region", { name: "Alpha rollout steps" })).toBeInTheDocument();
      expect(cards[1]).toHaveTextContent("Beta audit");
      expect(cards[1]).toHaveTextContent("0 of 1 step done");
      expect(within(cards[0]).queryByRole("table")).not.toBeInTheDocument();
    });

    describe("elapsed clock", () => {
      afterEach(() => {
        vi.useRealTimers();
      });

      const renderLive = (coordinator_progress: CoordinatorProgress[]) => {
        vi.useFakeTimers({ now: Date.parse(SERVER_NOW), toFake: ["setInterval", "clearInterval", "Date"] });
        return renderOverview({
          overview: makeOverview({ coordinator_progress, active: [] }),
          overviewFetchedAt: Date.parse(SERVER_NOW),
          nowMs: undefined,
        });
      };
      const elapsed = () => within(nowRunning()).getByTestId("coordinator-elapsed");

      it("ticks every second for an unfinished run when no job is active", () => {
        renderLive([snapshot({ first_seen_at: "2026-12-08T09:59:50Z" })]);
        expect(elapsed()).toHaveTextContent("10s");
        act(() => {
          vi.advanceTimersByTime(3000);
        });
        expect(elapsed()).toHaveTextContent("13s");
      });

      it("keeps a finished run fixed at finished_at minus first_seen_at and starts no clock", () => {
        // The 30 s session asks refetch interval is a timer too, so look only for the 1 s clock interval.
        vi.useFakeTimers({ now: Date.parse(SERVER_NOW), toFake: ["setInterval", "clearInterval", "Date"] });
        const setIntervalSpy = vi.spyOn(globalThis, "setInterval");
        renderOverview({
          overview: makeOverview({ coordinator_progress: [snapshot({ first_seen_at: "2026-12-08T09:59:40Z", finished_at: "2026-12-08T10:00:00Z" })], active: [] }),
          overviewFetchedAt: Date.parse(SERVER_NOW),
          nowMs: undefined,
        });
        expect(elapsed()).toHaveTextContent("20s");
        expect(setIntervalSpy.mock.calls.filter((call) => call[1] === 1000)).toHaveLength(0);
        act(() => {
          vi.advanceTimersByTime(5000);
        });
        expect(elapsed()).toHaveTextContent("20s");
      });
    });

    it("nests a matched job under the in_progress step with the same cells as a flat row", () => {
      renderProgress([snapshot()], [alphaJob({ id: "job-nested", effective_reasoning: "high", deadline_at: "2026-12-08T10:01:00Z" })]);

      const steps = within(nowRunning()).getByRole("region", { name: "Alpha rollout steps" });
      const items = within(steps)
        .getAllByRole("listitem")
        .filter((li) => li.hasAttribute("data-status"));
      expect(within(items[0]).queryByRole("table")).not.toBeInTheDocument();
      expect(within(items[2]).queryByRole("table")).not.toBeInTheDocument();
      const nested = within(items[1]).getByRole("table", { name: "Deploy jobs" });
      const cells = within(within(nested).getAllByRole("row").at(-1) as HTMLElement).getAllByRole("cell");
      expect(cells.map((cell) => cell.textContent)).toEqual(["job-nested", "Running", "worker-implement", "codex-main", "high", "5m 00s", "2/5 Run tests", "1m 00s Near timeout"]);
      expect(within(nested).getByRole("link", { name: "job-nested" })).toHaveAttribute("href", "/dashboard/jobs/job-nested");
      expect(within(nowRunning()).queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
    });

    it("collapses the nested jobs table from its Jobs summary and keeps the state when the anchor step moves", () => {
      const job = alphaJob({ id: "job-nested" });
      const { rerender } = renderProgress([snapshot()], [job]);
      const jobsDetails = () => screen.getByText("Jobs 1", { selector: "summary span" }).closest("details") as HTMLDetailsElement;
      expect(jobsDetails().open).toBe(true);

      act(() => {
        jobsDetails().open = false;
        fireEvent(jobsDetails(), new Event("toggle"));
      });

      const moved = snapshot({
        steps: [
          { title: "Prep", status: "done" },
          { title: "Deploy", status: "done" },
          { title: "Verify", status: "in_progress" },
        ],
      });
      rerender(
        <OverviewView
          overview={makeOverview({ coordinator_progress: [moved], active: [job] })}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          boards={[]}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );
      expect(jobsDetails().open).toBe(false);
      expect(within(jobsDetails()).getByRole("table", { name: "Verify jobs", hidden: true })).toBeInTheDocument();

      act(() => {
        jobsDetails().open = true;
        fireEvent(jobsDetails(), new Event("toggle"));
      });
      expect(jobsDetails().open).toBe(true);
    });

    it("shows a Close button only with onCloseProgress, passes the snapshot, and reports a failed close", async () => {
      const { unmount } = renderProgress([snapshot()], []);
      expect(screen.queryByRole("button", { name: "Close Alpha rollout" })).toBeNull();
      unmount();

      const onCloseProgress = vi.fn().mockResolvedValueOnce({ closed: true }).mockRejectedValueOnce(new Error("Daemon unavailable"));
      renderOverview({ overview: makeOverview({ coordinator_progress: [snapshot()], active: [] }), onCloseProgress });

      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Close Alpha rollout" }));
      });
      expect(onCloseProgress).toHaveBeenCalledWith(snapshot());
      expect(within(nowRunning()).queryByRole("alert")).toBeNull();

      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Close Alpha rollout" }));
      });
      expect(within(nowRunning()).getByRole("alert")).toHaveTextContent("Daemon unavailable");
    });

    it("shows visible column headings in the nested job table", () => {
      renderProgress([snapshot()], [alphaJob({ id: "job-nested" })]);
      const nested = screen.getByRole("table", { name: "Deploy jobs" });
      const thead = nested.querySelector("thead") as HTMLElement;
      expect(thead).not.toHaveClass("sr-only");
      expect(
        within(thead)
          .getAllByRole("columnheader")
          .map((th) => th.textContent),
      ).toEqual(["Job", "State", "Agent", "Target", "Reasoning", "Elapsed", "Steps", "Left"]);
    });

    it("navigates through onNavigate when a nested job link is clicked", () => {
      const { onNavigate } = renderProgress([snapshot()], [alphaJob({ id: "job-nested" })]);
      fireEvent.click(within(screen.getByRole("table", { name: "Deploy jobs" })).getByRole("link", { name: "job-nested" }));
      expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-nested");
    });

    it("falls back to the first pending step when no step is in_progress", () => {
      renderProgress(
        [
          snapshot({
            steps: [
              { title: "Prep", status: "done" },
              { title: "Deploy", status: "pending" },
              { title: "Verify", status: "pending" },
            ],
          }),
        ],
        [alphaJob({ id: "job-nested" })],
      );
      const items = within(screen.getByRole("region", { name: "Alpha rollout steps" }))
        .getAllByRole("listitem")
        .filter((li) => li.hasAttribute("data-status"));
      expect(within(items[1]).getByRole("table", { name: "Deploy jobs" })).toBeInTheDocument();
      expect(within(nowRunning()).getAllByRole("table")).toHaveLength(1);
    });

    it("keeps jobs in the flat table when the snapshot has no in_progress or pending step", () => {
      renderProgress(
        [
          snapshot({
            steps: [
              { title: "Prep", status: "done" },
              { title: "Deploy", status: "failed" },
            ],
          }),
        ],
        [alphaJob({ id: "job-flat" })],
      );
      const flat = within(nowRunning()).getByRole("table", { name: "Now running jobs" });
      expect(within(flat).getByRole("link", { name: "job-flat" })).toBeInTheDocument();
      expect(within(screen.getByRole("region", { name: "Alpha rollout steps" })).queryByRole("table")).not.toBeInTheDocument();
    });

    describe("wave placement", () => {
      const wave = (overrides: Partial<CoordinatorProgress> = {}) =>
        snapshot({
          main_repo_root: "/work/alpha",
          steps: [
            { title: "Phase 3: Hook", status: "done" },
            { title: "Phase 4: API", status: "in_progress" },
            { title: "Phase 5: UI", status: "in_progress" },
            { title: "Phase 6: Docs", status: "in_progress" },
          ],
          ...overrides,
        });
      const worktreeJob = (id: string, phase: string, overrides: Partial<OverviewActiveJob> = {}) =>
        makeActiveJob({ id, project_root: `/work/alpha/.worktrees/${phase}`, repo_root: "/work/alpha", branch: `refract/plan/${phase}`, ...overrides });
      const tableIds = (name: string) =>
        within(within(nowRunning()).getByRole("table", { name }))
          .getAllByRole("link")
          .map((link) => link.textContent);

      it("places each wave worktree job under the step of its phase in one card", () => {
        renderProgress([wave()], [worktreeJob("job-p4", "phase-04"), worktreeJob("job-p5", "phase-05"), worktreeJob("job-p6", "phase-06")]);
        expect(within(nowRunning()).getAllByRole("article")).toHaveLength(1);
        expect(tableIds("Phase 4: API jobs")).toEqual(["job-p4"]);
        expect(tableIds("Phase 5: UI jobs")).toEqual(["job-p5"]);
        expect(tableIds("Phase 6: Docs jobs")).toEqual(["job-p6"]);
        expect(within(nowRunning()).queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
        expect(within(nowRunning()).queryByRole("table", { name: "Alpha rollout jobs" })).not.toBeInTheDocument();
      });

      it("puts a job without a matching phase branch in the card-level table when several steps are in progress", () => {
        renderProgress([wave()], [alphaJob({ id: "job-main", repo_root: "/work/alpha", branch: "feat/alpha" }), worktreeJob("job-p7", "phase-07")]);
        const card = within(nowRunning()).getByRole("article");
        expect(within(card).getByRole("table", { name: "Alpha rollout jobs" })).toBeInTheDocument();
        expect(tableIds("Alpha rollout jobs")).toEqual(["job-main", "job-p7"]);
        expect(within(within(card).getByRole("region", { name: "Alpha rollout steps" })).queryByRole("table")).not.toBeInTheDocument();
        expect(within(nowRunning()).queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
      });

      it("does not match Phase 1 to a Phase 10 step", () => {
        renderProgress(
          [
            wave({
              steps: [
                { title: "Phase 10: Late", status: "in_progress" },
                { title: "Phase 11: Later", status: "in_progress" },
              ],
            }),
          ],
          [worktreeJob("job-p1", "phase-01"), worktreeJob("job-p10", "phase-10")],
        );
        expect(tableIds("Phase 10: Late jobs")).toEqual(["job-p10"]);
        expect(tableIds("Alpha rollout jobs")).toEqual(["job-p1"]);
      });

      it("prefers the card with the same project root over the repository fallback", () => {
        renderProgress(
          [wave(), wave({ repo_root: "/work/alpha/.worktrees/phase-05", title: "Worktree plan", steps: [{ title: "Build", status: "in_progress" }] })],
          [worktreeJob("job-p5", "phase-05"), worktreeJob("job-p4", "phase-04")],
        );
        expect(tableIds("Build jobs")).toEqual(["job-p5"]);
        expect(tableIds("Phase 4: API jobs")).toEqual(["job-p4"]);
      });

      it("collapses one wave jobs table without collapsing the other tables of the card", () => {
        renderProgress([wave()], [worktreeJob("job-p4", "phase-04"), worktreeJob("job-p5", "phase-05"), alphaJob({ id: "job-main", repo_root: "/work/alpha" })]);
        const details = (name: string) => within(nowRunning()).getByRole("table", { name, hidden: true }).closest("details") as HTMLDetailsElement;
        const p4 = details("Phase 4: API jobs");
        act(() => {
          p4.open = false;
          fireEvent(p4, new Event("toggle"));
        });
        expect(details("Phase 4: API jobs").open).toBe(false);
        expect(details("Phase 5: UI jobs").open).toBe(true);
        expect(details("Alpha rollout jobs").open).toBe(true);
      });

      it("never matches a null repository root to a null main repository root", () => {
        renderProgress([wave({ main_repo_root: null })], [worktreeJob("job-null", "phase-04", { repo_root: null })]);
        expect(tableIds("Now running jobs")).toEqual(["job-null"]);
        expect(within(nowRunning()).queryByRole("table", { name: "Phase 4: API jobs" })).not.toBeInTheDocument();
      });
    });

    it("shows unmatched and null-root jobs in the flat table and hides it when every job is nested", () => {
      renderProgress(
        [snapshot()],
        [alphaJob({ id: "job-nested" }), makeActiveJob({ id: "job-other", project_root: "/work/other" }), makeActiveJob({ id: "job-null", project_root: null })],
      );
      const flat = within(nowRunning()).getByRole("table", { name: "Now running jobs" });
      const flatIds = within(flat)
        .getAllByRole("link")
        .map((link) => link.textContent);
      expect(flatIds).toEqual(["job-other", "job-null"]);
      expect(within(screen.getByRole("table", { name: "Deploy jobs" })).getByRole("link", { name: "job-nested" })).toBeInTheDocument();
    });

    it("hides the flat table when every job is nested", () => {
      renderProgress([snapshot()], [alphaJob({ id: "job-nested" })]);
      expect(screen.queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
    });

    it("matches paths while ignoring a trailing slash and backslashes", () => {
      renderProgress([snapshot({ repo_root: "C:/work/alpha" })], [makeActiveJob({ id: "job-win", project_root: "C:\\work\\alpha\\" })]);
      expect(within(screen.getByRole("table", { name: "Deploy jobs" })).getByRole("link", { name: "job-win" })).toBeInTheDocument();
      expect(screen.queryByRole("table", { name: "Now running jobs" })).not.toBeInTheDocument();
    });

    it("shows No jobs are running only when there are no jobs and no snapshots", () => {
      const { rerender } = renderProgress([snapshot()], []);
      expect(screen.queryByText("No jobs are running.")).not.toBeInTheDocument();
      expect(screen.getByRole("article", { name: "Alpha rollout" })).toBeInTheDocument();
      expect(within(nowRunning()).queryByRole("table")).not.toBeInTheDocument();

      rerender(
        <OverviewView
          overview={makeOverview({ coordinator_progress: [], active: [] })}
          overviewFetchedAt={CLIENT_5M_AHEAD}
          overviewLoading={false}
          overviewError={null}
          boards={[]}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );
      expect(screen.getByText("No jobs are running.")).toBeInTheDocument();
    });

    it("renders the Reasoning column in Now running with effective_reasoning or default", () => {
      renderOverview({
        overview: makeOverview({
          active: [
            makeActiveJob({ id: "job-high", effective_reasoning: "high" }),
            makeActiveJob({ id: "job-empty", effective_reasoning: "" }),
            makeActiveJob({ id: "job-queued", state: "queued", started_at: null, effective_reasoning: undefined }),
          ],
        }),
      });
      const table = within(screen.getByRole("region", { name: "Now running" })).getByRole("table", { name: "Now running jobs" });
      const headers = within(table)
        .getAllByRole("columnheader")
        .map((th) => th.textContent);
      expect(headers).toContain("Reasoning");
      const reasoningIndex = headers.indexOf("Reasoning");
      const rows = within(table).getAllByRole("row");
      expect(within(rows[1]).getAllByRole("cell")[reasoningIndex]).toHaveTextContent("high");
      expect(within(rows[2]).getAllByRole("cell")[reasoningIndex]).toHaveTextContent("default");
      expect(within(rows[3]).getAllByRole("cell")[reasoningIndex]).toHaveTextContent("default");
    });
  });

  describe("session asks", { timeout: 20_000 }, () => {
    it("shows a session question card in Needs attention and keeps the job question", async () => {
      renderOverview({
        loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }),
        overview: makeOverview({
          active: [makeActiveJob({ id: "job-ask", pending_question: { question_id: "q-1", text: "Deploy?" }, deadline_at: "2026-12-08T10:30:00Z", timeout_s: 3600 })],
        }),
      });

      const needsAttention = screen.getByRole("region", { name: "Needs attention" });
      expect(await within(needsAttention).findByRole("group", { name: /Which environment\?/ })).toBeInTheDocument();
      expect(attentionItem(needsAttention, "Deploy?")).toBeInTheDocument();
      expect(within(needsAttention).queryByText("Nothing needs you.")).toBeNull();
    });

    it("shows and answers a session ask when the overview failed to load", async () => {
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ overview: null, overviewError: "Overview failed", loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }), answerSessionAsk });

      const needsAttention = screen.getByRole("region", { name: "Needs attention" });
      fireEvent.click(await within(needsAttention).findByRole("radio", { name: /prod/ }));
      fireEvent.click(within(needsAttention).getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which environment?": { labels: ["prod"], other: "" } } }));
      expect(within(needsAttention).queryByText("Nothing needs you.")).toBeNull();
    });

    it("answers a single-choice question and sends the label", async () => {
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }), answerSessionAsk });

      fireEvent.click(await screen.findByRole("radio", { name: /prod/ }));
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which environment?": { labels: ["prod"], other: "" } } }));
    });

    it("answers a multi-choice question and sends every checked label", async () => {
      const ask = makeSessionAsk({ questions: [{ question: "Which checks?", options: [{ label: "lint" }, { label: "unit" }, { label: "e2e" }], multiSelect: true }] });
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [ask] }), answerSessionAsk });

      fireEvent.click(await screen.findByRole("checkbox", { name: "lint" }));
      fireEvent.click(screen.getByRole("checkbox", { name: "unit" }));
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which checks?": { labels: ["lint", "unit"], other: "" } } }));
    });

    it("answers with Other text", async () => {
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [makeSessionAsk()] }), answerSessionAsk });

      fireEvent.change(await screen.findByRole("textbox", { name: /Other answer for Which environment\?/ }), { target: { value: "canary" } });
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-1", { answers: { "Which environment?": { labels: [], other: "canary" } } }));
    });

    it("shows a reply request with a text area and sends the reply", async () => {
      const ask = makeSessionAsk({ id: "ask-2", kind: "reply", questions: [], message: "Which file should I edit?" });
      const answerSessionAsk = vi.fn().mockResolvedValue({ state: "answered" });
      renderOverview({ loadSessionAsks: () => Promise.resolve({ items: [ask] }), answerSessionAsk });

      expect(await screen.findByText("Which file should I edit?")).toBeInTheDocument();
      fireEvent.change(screen.getByRole("textbox", { name: "Reply" }), { target: { value: "main.py" } });
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      await waitFor(() => expect(answerSessionAsk).toHaveBeenCalledWith("ask-2", { reply: "main.py" }));
    });

    it("shows Answered elsewhere when the server answers 409", async () => {
      let items = [makeSessionAsk()];
      const loadSessionAsks = vi.fn(() => Promise.resolve({ items }));
      const answerSessionAsk = vi.fn(() => {
        items = [];
        return Promise.reject(new DashboardApiError("Session ask is closed", 409, "ask_closed"));
      });
      renderOverview({ loadSessionAsks, answerSessionAsk });

      fireEvent.click(await screen.findByRole("radio", { name: /staging/ }));
      fireEvent.click(screen.getByRole("button", { name: "Submit" }));

      expect(await screen.findByText("Answered elsewhere")).toBeInTheDocument();
      await waitFor(() => expect(loadSessionAsks).toHaveBeenCalledTimes(2));
      expect(screen.queryByRole("group", { name: /Which environment\?/ })).toBeNull();
    });

    it("refreshes the cards when the session-asks query is invalidated, as the session_question event does", async () => {
      let items: SessionAsk[] = [];
      const loadSessionAsks = vi.fn(() => Promise.resolve({ items }));
      const { queryClient } = renderOverview({ loadSessionAsks });
      await waitFor(() => expect(loadSessionAsks).toHaveBeenCalledTimes(1));
      expect(screen.queryByRole("group", { name: /Which environment\?/ })).toBeNull();

      items = [makeSessionAsk()];
      await act(async () => {
        await queryClient.invalidateQueries({ queryKey: ["session-asks"] });
      });

      expect(await screen.findByRole("group", { name: /Which environment\?/ })).toBeInTheDocument();
      expect(loadSessionAsks).toHaveBeenCalledTimes(2);
    });
  });

  describe("summary strip", () => {
    const summary = () => screen.getByRole("region", { name: "Summary" });
    const item = (label: string) => within(summary()).getByText(label).parentElement as HTMLElement;
    const plan = (overrides: Partial<CoordinatorProgress> = {}): CoordinatorProgress => ({
      repo_root: "/work/web",
      title: "Web plan",
      steps: [
        { title: "Phase 1: Setup", status: "done" },
        { title: "Phase 2: Build", status: "in_progress" },
      ],
      first_seen_at: "2026-12-08T09:55:00Z",
      updated_at: "2026-12-08T09:58:00Z",
      finished_at: null,
      branch: null,
      ...overrides,
    });

    it("sits above the cards and shows running plans with the current step of the first, errors in 24 hours, and active boards", () => {
      const { onNavigate } = renderOverview({
        overview: makeOverview({
          coordinator_progress: [
            plan({ repo_root: "/work/old", title: "Old plan", finished_at: "2026-12-08T09:59:00Z" }),
            plan(),
            plan({ repo_root: "/work/api", title: "Api plan" }),
          ],
          recent_failures: { since: "2026-12-07T10:00:00Z", count: 3, jobs: [] },
        }),
        boards: [...BOARDS, { id: "b4", project: "/work/web", slug: "stuck", status: "BLOCKED", current_phase: 3, updated_at: BOARD_AT }],
      });
      expect(summary().compareDocumentPosition(screen.getByRole("region", { name: "Now running" })) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
      expect(within(summary()).queryByRole("heading")).toBeNull();

      const plans = item("Running plans");
      expect(plans).toHaveTextContent("Running plans2Web planCurrent step: Phase 2: Build");

      const errors = item("Errors in the last 24 hours");
      expect(errors).toHaveTextContent("3");
      const failedLink = within(errors).getByRole("link", { name: "View failed jobs" });
      expect(failedLink).toHaveAttribute("href", "/dashboard/jobs?state=failed");
      fireEvent.click(failedLink);
      expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?state=failed");

      const boards = item("Active boards");
      expect(boards).toHaveTextContent("Active boards3");
      expect(within(boards).getByText("2 active")).toBeInTheDocument();
      expect(within(boards).getByText("1 done")).toBeInTheDocument();
      expect(within(boards).getByText("1 blocked")).toHaveClass("bg-warning-surface");
      expect(within(boards).getByText("Warning: 1 blocked.")).toHaveClass("sr-only");
    });

    it("shows explicit states when nothing runs and when data is missing", () => {
      const { rerender } = renderOverview({ overview: makeOverview({ coordinator_progress: [] }), boards: [] });
      expect(item("Running plans")).toHaveTextContent("Running plans0No plan is running.");
      expect(item("Errors in the last 24 hours")).toHaveTextContent("0");
      expect(item("Active boards")).toHaveTextContent("Active boards0No boards yet.");

      rerender(<OverviewView overview={null} overviewLoading={true} overviewError={null} boards={null} boardsLoading={true} onNavigate={vi.fn()} nowMs={CLIENT_5M_AHEAD} />);
      expect(item("Running plans")).toHaveTextContent("Running plansUnknownLoading…");
      expect(item("Errors in the last 24 hours")).toHaveTextContent("UnknownLoading…");
      expect(within(item("Errors in the last 24 hours")).queryByRole("link")).toBeNull();
      expect(item("Active boards")).toHaveTextContent("Active boardsUnknownLoading…");

      rerender(<OverviewView overview={null} overviewLoading={false} overviewError="Down" boards={null} boardsError="Down" onNavigate={vi.fn()} nowMs={CLIENT_5M_AHEAD} />);
      expect(item("Running plans")).toHaveTextContent("UnknownNot available");
      expect(item("Active boards")).toHaveTextContent("UnknownNot available");
    });

    it("shows None when the first running plan has no current step", () => {
      renderOverview({ overview: makeOverview({ coordinator_progress: [plan({ steps: [{ title: "Phase 1", status: "done" }] })] }) });
      expect(item("Running plans")).toHaveTextContent("Current step: None");
    });
  });

  describe("plan cards", () => {
    const plan = (overrides: Partial<CoordinatorProgress> = {}): CoordinatorProgress => ({
      repo_root: "/work/web/.worktrees/plan",
      main_repo_root: "/work/web",
      title: "Web plan",
      steps: [
        { title: "Phase 1", status: "done" },
        { title: "Phase 2", status: "done" },
        { title: "Phase 3", status: "in_progress" },
        { title: "Phase 4", status: "pending" },
      ],
      first_seen_at: "2026-12-08T09:55:00Z",
      updated_at: "2026-12-08T09:58:00Z",
      finished_at: null,
      branch: null,
      ...overrides,
    });
    const card = () => within(screen.getByRole("region", { name: "Now running" })).getByRole("article", { name: "Web plan" });

    it("shows the current step, steps done with a progress bar, and folds done steps into a collapsed row", () => {
      renderOverview({ overview: makeOverview({ coordinator_progress: [plan()], active: [] }) });
      expect(within(card()).getByTestId("coordinator-current")).toHaveTextContent("Current step: Phase 3");
      expect(within(card()).getByText("2 of 4 steps done")).toBeInTheDocument();
      expect(within(card()).getByRole("progressbar", { name: "Web plan progress" })).toHaveAttribute("aria-valuenow", "50");
      const folded = within(card()).getByText("Steps 1 to 2 done").closest("details") as HTMLDetailsElement;
      expect(folded.open).toBe(false);
      const steps = within(card()).getByRole("region", { name: "Web plan steps" });
      expect(folded).toContainElement(within(steps).getByText("Phase 1"));
      expect(folded).not.toContainElement(within(steps).getByText("Phase 3"));
      expect(folded).not.toContainElement(within(steps).getByText("Phase 4"));
    });

    it("links Open console to the plan's repository and Open board to its one unfinished board", () => {
      const { onNavigate } = renderOverview({ overview: makeOverview({ coordinator_progress: [plan()], active: [] }) });
      const consoleLink = within(card()).getByRole("link", { name: "Open console for Web plan" });
      expect(consoleLink).toHaveAttribute("href", "/dashboard/jobs?repo=%2Fwork%2Fweb");
      const boardLink = within(card()).getByRole("link", { name: "Open board redesign" });
      expect(boardLink).toHaveAttribute("href", "/dashboard/boards/b2");
      fireEvent.click(consoleLink);
      expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs?repo=%2Fwork%2Fweb");
    });

    it("shows no Open board link when no unfinished board or several boards match", () => {
      const { rerender } = renderOverview({
        overview: makeOverview({ coordinator_progress: [plan({ main_repo_root: "/work/api", repo_root: "/work/api" })], active: [] }),
        boards: BOARDS.filter((board) => board.slug !== "audit"),
      });
      expect(within(card()).getByRole("link", { name: "Open console for Web plan" })).toBeInTheDocument();
      expect(within(card()).queryByRole("link", { name: /Open board/ })).toBeNull();

      rerender(
        <OverviewView
          overview={makeOverview({ coordinator_progress: [plan()], active: [] })}
          overviewLoading={false}
          overviewError={null}
          boards={[...BOARDS, { id: "b9", project: "/work/web", slug: "second", status: "ACTIVE", current_phase: null, updated_at: BOARD_AT }]}
          onNavigate={vi.fn()}
          nowMs={CLIENT_5M_AHEAD}
        />,
      );
      expect(within(card()).queryByRole("link", { name: /Open board/ })).toBeNull();
    });

    it("shows a job title above its ID in the jobs table", () => {
      renderOverview({ overview: makeOverview({ active: [makeActiveJob({ title: "redesign · Phase 2: Tools" })] }) });
      const link = within(screen.getByRole("table", { name: "Now running jobs" })).getByRole("link", { name: /job-run-1/ });
      expect(link).toHaveTextContent("redesign · Phase 2: Toolsjob-run-1");
    });
  });

  describe("needs attention details", () => {
    const failure = (overrides: Partial<OverviewFailureJob> = {}): OverviewFailureJob => ({
      id: "job-fail",
      agent: "worker",
      target: "codex",
      failure_kind: null,
      finished_at: "2026-12-08T09:48:00Z",
      ...overrides,
    });
    const renderFailures = (jobs: OverviewFailureJob[]) =>
      renderOverview({ overview: makeOverview({ active: [], recent_failures: { since: "2026-12-07T10:00:00Z", count: jobs.length, jobs } }) });
    const needsAttention = () => screen.getByRole("region", { name: "Needs attention" });

    it("shows the job title, the failure kind, and the first error line as the cause", () => {
      renderFailures([failure({ title: "redesign · Phase 2: Tools", failure_kind: "transient", error_head: "Rate limit reached for model" })]);
      const item = attentionItem(needsAttention(), "job-fail");
      expect(within(item).getByText("redesign · Phase 2: Tools")).toBeInTheDocument();
      expect(item).toHaveTextContent("Cause: transient Rate limit reached for model");
      expect(item).toHaveTextContent("Finished 12 minutes ago");
      expect(within(item).getByRole("link", { name: "Details for job job-fail" })).toHaveAttribute("href", "/dashboard/jobs/job-fail");
    });

    it("shows the first error line without a failure kind and says Cause unknown when both are missing", () => {
      renderFailures([failure({ id: "job-a", error_head: "Traceback: boom" }), failure({ id: "job-b", agent: null })]);
      expect(attentionItem(needsAttention(), "job-a")).toHaveTextContent("Cause: Traceback: boom");
      const unknown = attentionItem(needsAttention(), "job-b");
      expect(unknown).toHaveTextContent("Cause unknown");
      expect(unknown).toHaveTextContent("Agent not set");
      expect(unknown).not.toHaveTextContent(/retry/i);
    });

    it("shows a queued job's age from its creation time", () => {
      renderOverview({
        overview: makeOverview({
          active: [makeActiveJob({ id: "job-q", state: "queued", started_at: null, pending_question: { question_id: "q", text: "Which branch?" } })],
        }),
      });
      expect(attentionItem(needsAttention(), "Which branch?")).toHaveTextContent("Created 10 minutes ago");
    });
  });

  describe("board rows", () => {
    it("show the status, the current phase title, phase progress, and an Open board link", () => {
      const { onNavigate } = renderOverview({
        boards: [
          {
            id: "b1",
            project: "/work/api",
            slug: "swarm",
            status: "BLOCKED",
            current_phase: 2,
            current_phase_title: "Tools",
            phases_done: 1,
            phases_total: 4,
            updated_at: BOARD_AT,
          },
          { id: "b2", project: "/work/api", slug: "tidy", status: "ACTIVE", current_phase: null, phases_total: 3, updated_at: BOARD_AT },
        ],
      });
      const boards = screen.getByRole("region", { name: "Boards" });
      const swarm = within(boards).getByRole("link", { name: "swarm" }).closest("li") as HTMLElement;
      expect(within(swarm).getByText("Blocked")).toHaveClass("bg-warning-surface");
      expect(swarm).toHaveTextContent("Phase 2: Tools · 1 of 4 phases done");
      const tidy = within(boards).getByRole("link", { name: "tidy" }).closest("li") as HTMLElement;
      expect(tidy).toHaveTextContent("No current phase · 3 phases");
      fireEvent.click(within(swarm).getByRole("link", { name: "Open board swarm" }));
      expect(onNavigate).toHaveBeenCalledWith("/dashboard/boards/b1");
    });
  });
});
