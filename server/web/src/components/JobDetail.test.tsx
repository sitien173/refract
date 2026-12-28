import { fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { JobDetailSchema } from "../api";
import type { DashboardTab } from "../router";
import { JobActions } from "./JobActions";
import { JobDetail } from "./JobDetail";

function Harness({ initial = "transcript", ...props }: { initial?: DashboardTab } & Omit<React.ComponentProps<typeof JobDetail>, "tab" | "onTabChange">) {
  const [tab, setTab] = useState<DashboardTab>(initial);
  return <JobDetail {...props} tab={tab} onTabChange={setTab} />;
}
it("shows loading and 404 deep-link messages", () => {
  const { rerender } = render(<Harness detail={null} events={[]} actions={null} loading />);
  expect(screen.getByText("Loading job…")).toBeInTheDocument();
  rerender(<Harness detail={null} events={[]} actions={null} error={{ status: 404, message: "missing" }} />);
  expect(screen.getByRole("alert")).toHaveTextContent("Job not found");
});
it("surfaces output loading and unavailable state", () => {
  render(
    <Harness
      detail={{ id: "j1", state: "succeeded", prompt: "Prompt", result: { text: "Answer" } } as never}
      events={[]}
      actions={null}
      outputLoading
      outputStatus={{ events: [], next: 0, has_more: false, available: false, state: "succeeded", terminal: true }}
    />,
  );
  expect(screen.getByText("Loading output…")).toBeInTheDocument();
  expect(screen.getByText("Output unavailable")).toBeInTheDocument();
});
it("shows job metadata and transcript output", () => {
  render(
    <Harness
      detail={{ id: "j1", state: "succeeded", prompt: "Prompt", result: { text: "Answer" } } as never}
      events={[{ id: "assistant-0", attempt: 1, kind: "assistant", text: "event text" }]}
      actions={<div>Actions</div>}
    />,
  );
  expect(screen.getByText("Job j1")).toBeInTheDocument();
  expect(screen.getByText("event text")).toBeInTheDocument();
});
it("renders prompt, result, and metadata tabs with the detail fields", () => {
  const detail = {
    id: "j1",
    state: "succeeded",
    agent: "wf",
    target: "pi",
    prompt: "The prompt",
    result: { text: "The answer", model: "m1", error: null },
    from_job: "job-0",
    started_at: "2026-01-01T00:00:00Z",
    finished_at: null,
  } as never;
  render(<Harness detail={detail} events={[]} actions={null} />);
  expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Transcript", "Prompt", "Result", "Metadata", "Attempts"]);
  expect(screen.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");
  fireEvent.click(screen.getByRole("tab", { name: "Prompt" }));
  expect(screen.getByRole("tabpanel", { name: "Prompt" })).toHaveTextContent("The prompt");
  fireEvent.click(screen.getByRole("tab", { name: "Result" }));
  expect(screen.getByRole("tabpanel", { name: "Result" })).toHaveTextContent("The answer");
  fireEvent.click(screen.getByRole("tab", { name: "Metadata" }));
  const panel = screen.getByRole("tabpanel", { name: "Metadata" });
  expect(panel).toHaveTextContent("Started");
  expect(panel).toHaveTextContent("2026-01-01T00:00:00Z");
  expect(panel).toHaveTextContent("m1");
  expect(panel).toHaveTextContent("From job");
  expect(panel).toHaveTextContent("job-0");
  expect(panel).not.toHaveTextContent("Retry of");
});
it("opens on the requested tab and keeps the transcript mounted while hidden", () => {
  const detail = { id: "j1", state: "succeeded", prompt: "P", result: { text: "R" } } as never;
  render(<Harness initial="result" detail={detail} events={[{ id: "assistant-0", attempt: 1, kind: "assistant", text: "kept row" }]} actions={null} />);
  expect(screen.getByRole("tab", { name: "Result" })).toHaveAttribute("aria-selected", "true");
  expect(screen.getByText("kept row")).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Output transcript" })).not.toBeInTheDocument();
});
it("keeps the loaded detail and actions mounted with a warning when a later refresh fails", () => {
  const detail = { id: "j1", state: "running", prompt: "Prompt", result: { text: "Answer" } } as never;
  render(<Harness detail={detail} events={[]} actions={<button type="button">Keep me</button>} error={{ status: 500, message: "server down" }} />);
  expect(screen.getByText("Job j1")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Keep me" })).toBeInTheDocument();
  const status = screen.getByText(/server down/).closest('[role="status"]');
  expect(status).toHaveClass("callout-warning");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});
it("replaces the detail with an error only when nothing has loaded", () => {
  render(<Harness detail={null} events={[]} actions={null} error={{ status: 500, message: "server down" }} />);
  expect(screen.getByRole("alert")).toHaveTextContent("server down");
});
it("keeps every transcript row and expanded rows after switching tabs and back", () => {
  const events = [
    ...Array.from({ length: 120 }, (_, index) => ({ id: `assistant-${index}`, attempt: 1, kind: "assistant" as const, text: `row ${index}`, state: "completed" })),
    { id: "thinking-120", attempt: 1, kind: "thinking" as const, text: "deep thought" },
  ];
  render(<Harness detail={{ id: "j1", state: "succeeded", prompt: "Prompt", result: { text: "Answer" } } as never} events={events} actions={null} />);
  expect(screen.getByText("row 0")).toBeInTheDocument();
  expect(screen.getByText("row 119")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^Thinking/ }));
  expect(screen.getByText("deep thought")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("tab", { name: "Prompt" }));
  expect(screen.getByRole("tabpanel", { name: "Prompt" })).toHaveTextContent("Prompt");
  fireEvent.click(screen.getByRole("tab", { name: "Transcript" }));
  expect(screen.getByText("deep thought")).toBeInTheDocument();
  expect(screen.getByText("row 0")).toBeInTheDocument();
}, 20_000);
it("renders prompt and result as markdown and hostile HTML as text", () => {
  const detail = {
    id: "j1",
    state: "succeeded",
    prompt: "# Prompt heading\n\n<script>alert(1)</script>",
    result: { text: '**bold result**\n\n<img src=x onerror="alert(1)">' },
  } as never;
  const { container } = render(<Harness detail={detail} events={[]} actions={null} initial="prompt" />);
  expect(screen.getByRole("heading", { name: "Prompt heading" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("tab", { name: "Result" }));
  expect(screen.getByText("bold result").tagName).toBe("STRONG");
  expect(container.querySelector("script")).toBeNull();
  expect(container.querySelector("img")).toBeNull();
  expect(screen.getByRole("tabpanel", { name: "Result" })).toHaveTextContent("onerror");
});
it("shows a placeholder when there is no result yet", () => {
  render(<Harness detail={{ id: "j1", state: "running", prompt: "p", result: null } as never} events={[]} actions={null} initial="result" />);
  expect(screen.getByRole("tabpanel", { name: "Result" })).toHaveTextContent("No result yet.");
});
it("resets transcript toggles when the job changes", () => {
  const events = [{ id: "thinking-0", attempt: 1, kind: "thinking", text: "deep thought" }];
  const job = (id: string) => ({ id, state: "running", prompt: "p" }) as never;
  const { rerender } = render(<Harness detail={job("j1")} events={events} actions={null} />);
  fireEvent.click(screen.getByRole("button", { name: /^Thinking/ }));
  expect(screen.getByText("deep thought")).toBeInTheDocument();
  rerender(<Harness detail={job("j2")} events={events} actions={null} />);
  expect(screen.queryByText("deep thought")).toBeNull();
});
it("treats an unfinished assistant message as complete once the output is terminal", () => {
  const events = [{ id: "assistant-0", attempt: 1, kind: "assistant", text: "**done**" }];
  const detail = { id: "j1", state: "succeeded", prompt: "p" } as never;
  const status = { events: [], next: 1, has_more: false, available: true, state: "succeeded", terminal: true };
  const { container, rerender } = render(<Harness detail={detail} events={events} actions={null} />);
  expect(container.querySelector("strong")).toBeNull();
  rerender(<Harness detail={detail} events={events} actions={null} outputStatus={status} />);
  expect(container.querySelector("strong")).toHaveTextContent("done");
});

it("shows the progress strip above the tabs", () => {
  const detail = { id: "j1", state: "running", started_at: "2026-01-01T00:00:00Z", finished_at: null, timeout_s: 60, prompt: "P", result: { text: "R" } } as never;
  render(
    <Harness
      detail={detail}
      events={[]}
      stats={{
        toolCount: 5,
        turnCount: 2,
        telemetry: null,
        costUsd: null,
        numTurns: null,
        totalCostUsd: null,
        lastAttempt: null,
        attempt: 1,
        targetCount: null,
        currentStep: null,
      }}
      actions={null}
    />,
  );
  const strip = screen.getByRole("region", { name: "Job progress" });
  expect(strip).toHaveTextContent("Tools5");
  expect(strip.compareDocumentPosition(screen.getByRole("tablist")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("shows the steps checklist above the transcript when the detail has steps", () => {
  const detail = {
    id: "j1",
    state: "running",
    prompt: "P",
    result: { text: null },
    steps: [
      { title: "Write failing test", status: "done" },
      { title: "Implement component", status: "in_progress" },
    ],
  } as never;
  render(<Harness detail={detail} events={[{ id: "assistant-0", attempt: 1, kind: "assistant", text: "working" }]} actions={null} />);
  const checklist = screen.getByRole("region", { name: "Steps" });
  const transcript = screen.getByRole("region", { name: "Output transcript" });
  expect(checklist).toHaveTextContent("Write failing test");
  expect(checklist).toHaveTextContent("Implement component");
  expect(checklist.compareDocumentPosition(transcript) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("renders no steps checklist when the detail has no steps", () => {
  const { rerender } = render(<Harness detail={{ id: "j1", state: "running", prompt: "P", result: { text: null }, steps: null } as never} events={[]} actions={null} />);
  expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();
  rerender(<Harness detail={{ id: "j1", state: "running", prompt: "P", result: { text: null } } as never} events={[]} actions={null} />);
  expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();
  rerender(<Harness detail={{ id: "j1", state: "running", prompt: "P", result: { text: null }, steps: [] } as never} events={[]} actions={null} />);
  expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();
});

it("keeps transcript state intact when steps arrive and update", () => {
  const events = [{ id: "thinking-0", attempt: 1, kind: "thinking" as const, text: "deep thought" }];
  const base = { id: "j1", state: "running", prompt: "P", result: { text: null } };
  const { rerender } = render(<Harness detail={{ ...base, steps: null } as never} events={events} actions={null} />);
  fireEvent.click(screen.getByRole("button", { name: /^Thinking/ }));
  expect(screen.getByText("deep thought")).toBeInTheDocument();

  rerender(<Harness detail={{ ...base, steps: [{ title: "Step one", status: "in_progress" }] } as never} events={events} actions={null} />);
  expect(screen.getByRole("region", { name: "Steps" })).toHaveTextContent("Step one");
  expect(screen.getByText("deep thought")).toBeInTheDocument();

  rerender(
    <Harness
      detail={
        {
          ...base,
          steps: [
            { title: "Step one", status: "done" },
            { title: "Step two", status: "in_progress" },
          ],
        } as never
      }
      events={events}
      actions={null}
    />,
  );
  expect(screen.getByRole("region", { name: "Steps" })).toHaveTextContent("Step two");
  expect(screen.getByText("deep thought")).toBeInTheDocument();
});

it("compensates transcript panel scrollTop when steps arrive above a scrolled transcript without shifting on job switch", () => {
  const base = { id: "j1", state: "running", prompt: "P", result: { text: null } };
  const { container, rerender } = render(<Harness detail={{ ...base, steps: null } as never} events={[]} actions={null} />);

  const transcriptPanel = screen.getByRole("tabpanel", { name: "Transcript" });
  transcriptPanel.scrollTop = 500;

  const slot = container.querySelector('[data-slot="steps-slot"]') as HTMLDivElement | null;
  expect(slot).not.toBeNull();
  let slotHeight = 0;
  if (slot) {
    slot.getBoundingClientRect = () => ({ top: 100, bottom: 100 + slotHeight, left: 0, right: 600, width: 600, height: slotHeight, x: 0, y: 100, toJSON: () => ({}) });
  }

  slotHeight = 48;
  rerender(<Harness detail={{ ...base, steps: [{ title: "Step one", status: "in_progress" }] } as never} events={[]} actions={null} />);
  expect(transcriptPanel.scrollTop).toBe(548);

  // Toggling the steps disclosure syncs the stored height baseline so a subsequent update with unchanged height does not jump.
  slotHeight = 160;
  const details = screen.getByRole("region", { name: "Steps" }).querySelector("details");
  expect(details).not.toBeNull();
  if (details) {
    details.open = true;
    fireEvent(details, new Event("toggle"));
  }
  expect(transcriptPanel.scrollTop).toBe(660);

  rerender(<Harness detail={{ ...base, steps: [{ title: "Step one", status: "done" }] } as never} events={[]} actions={null} />);
  expect(transcriptPanel.scrollTop).toBe(660);

  slotHeight = 0;
  rerender(<Harness detail={{ ...base, id: "j2", steps: null } as never} events={[]} actions={null} />);
  expect(transcriptPanel.scrollTop).toBe(660);
});

it("does not move the transcript when the capped header absorbs the steps", () => {
  const base = { id: "j1", state: "running", prompt: "P", result: { text: null } };
  const { container, rerender } = render(<Harness detail={{ ...base, steps: null } as never} events={[]} actions={null} />);
  const transcriptPanel = screen.getByRole("tabpanel", { name: "Transcript" });
  transcriptPanel.scrollTop = 500;
  const slot = container.querySelector('[data-slot="steps-slot"]') as HTMLDivElement;
  const summary = slot.previousElementSibling as HTMLDivElement;
  let slotHeight = 0;
  slot.getBoundingClientRect = () => ({ height: slotHeight }) as DOMRect;
  // The header is at its cap: the part above the steps hides 86 px.
  Object.defineProperty(summary, "scrollHeight", { configurable: true, get: () => 256 });
  Object.defineProperty(summary, "clientHeight", { configurable: true, get: () => 170 });

  slotHeight = 40;
  rerender(<Harness detail={{ ...base, steps: [{ title: "Step one", status: "in_progress" }] } as never} events={[]} actions={null} />);
  expect(transcriptPanel.scrollTop).toBe(500);
});

it("does not move the transcript when the capped header scrolls to fit the open steps", () => {
  const base = { id: "j1", state: "running", prompt: "P", result: { text: null } };
  const { container, rerender } = render(<Harness detail={{ ...base, steps: null } as never} events={[]} actions={null} />);
  const transcriptPanel = screen.getByRole("tabpanel", { name: "Transcript" });
  transcriptPanel.scrollTop = 500;
  const slot = container.querySelector('[data-slot="steps-slot"]') as HTMLDivElement;
  const summary = slot.previousElementSibling as HTMLDivElement;
  const header = slot.parentElement as HTMLDivElement;
  expect(summary).toHaveClass("min-h-18");
  let slotHeight = 0;
  slot.getBoundingClientRect = () => ({ height: slotHeight }) as DOMRect;
  // The part above the steps keeps 72 px of its 92 px, so the header hides the rest of the steps.
  Object.defineProperty(summary, "scrollHeight", { configurable: true, get: () => 92 });
  Object.defineProperty(summary, "clientHeight", { configurable: true, get: () => 72 });
  Object.defineProperty(header, "scrollHeight", { configurable: true, get: () => 200 });
  Object.defineProperty(header, "clientHeight", { configurable: true, get: () => 92 });

  slotHeight = 128;
  rerender(<Harness detail={{ ...base, steps: [{ title: "Step one", status: "in_progress" }] } as never} events={[]} actions={null} />);
  expect(transcriptPanel.scrollTop).toBe(500);
});

it("renders a fixed header with state badge, fixed tab list, and keyboard-focusable scrollable tab panels", () => {
  const detail = {
    id: "j1",
    state: "running",
    agent: "worker-implement",
    target: "codex-main",
    prompt: "The prompt",
    result: { text: "The answer" },
    steps: [
      { title: "Step one", status: "done" },
      { title: "Step two", status: "in_progress" },
    ],
  } as never;
  const { container } = render(<Harness detail={detail} events={[]} actions={<button type="button">Cancel</button>} />);

  const section = screen.getByRole("region", { name: "Job detail" });
  expect(section).toHaveClass("flex-1", "min-h-0");

  const header = container.querySelector('[data-slot="job-detail-header"]') as HTMLElement | null;
  expect(header).not.toBeNull();
  expect(header).toHaveClass("shrink-0");
  expect(header).toHaveTextContent("Job j1");
  expect(header?.querySelector('[data-state-tone="primary"]')).toHaveTextContent("running");
  expect(header).toHaveTextContent("worker-implement");
  expect(header).toHaveTextContent("codex-main");
  expect(header).toHaveTextContent("Cancel");
  expect(header?.querySelector("details")).not.toHaveAttribute("open");
  expect(header?.querySelector("summary")).toHaveTextContent("Steps 1/2");

  const tablist = screen.getByRole("tablist", { name: "Job sections" });
  expect(tablist).toHaveClass("shrink-0");

  for (const tabName of ["Transcript", "Prompt", "Result", "Metadata", "Attempts"]) {
    fireEvent.click(screen.getByRole("tab", { name: tabName }));
    const panel = screen.getByRole("tabpanel", { name: tabName });
    expect(panel).toHaveClass("overflow-y-auto", "min-h-0", "flex-1");
    expect(panel).toHaveAttribute("tabindex", "0");
  }
});

it("preserves transcript scroll position across tab switches and resets non-transcript tabs to the top", () => {
  const detail = { id: "j1", state: "succeeded", prompt: "Long prompt", result: { text: "Long result" } };
  const { rerender } = render(<Harness detail={detail as never} events={[{ id: "assistant-0", attempt: 1, kind: "assistant", text: "row" }]} actions={null} />);

  const transcriptPanel = screen.getByRole("tabpanel", { name: "Transcript" });
  transcriptPanel.scrollTop = 320;
  fireEvent.scroll(transcriptPanel);

  fireEvent.click(screen.getByRole("tab", { name: "Prompt" }));
  const promptPanel = screen.getByRole("tabpanel", { name: "Prompt" });
  expect(promptPanel.scrollTop).toBe(0);
  promptPanel.scrollTop = 180;

  fireEvent.click(screen.getByRole("tab", { name: "Result" }));
  expect(screen.getByRole("tabpanel", { name: "Result" }).scrollTop).toBe(0);

  fireEvent.click(screen.getByRole("tab", { name: "Prompt" }));
  expect(screen.getByRole("tabpanel", { name: "Prompt" }).scrollTop).toBe(0);

  // Simulate browser resetting scrollTop to 0 while the kept-mounted transcript panel was hidden.
  transcriptPanel.scrollTop = 0;
  fireEvent.click(screen.getByRole("tab", { name: "Transcript" }));
  expect(screen.getByRole("tabpanel", { name: "Transcript" }).scrollTop).toBe(320);

  // Staying on a non-transcript tab while switching to another job also resets it to top.
  fireEvent.click(screen.getByRole("tab", { name: "Prompt" }));
  const activePrompt = screen.getByRole("tabpanel", { name: "Prompt" });
  activePrompt.scrollTop = 140;
  rerender(<Harness detail={{ ...detail, id: "j2" } as never} events={[]} actions={null} />);
  expect(screen.getByRole("tabpanel", { name: "Prompt" }).scrollTop).toBe(0);
});

it("renders the Attempts tab with the failover chain and table and handles null or missing attempts", () => {
  const detail = {
    id: "j1",
    state: "succeeded",
    prompt: "P",
    result: { text: "R" },
    attempts: [
      {
        seq: 1,
        reason: "initial",
        target: "primary",
        backend: "claude",
        model: "claude-sonnet",
        state: "failed",
        failure_kind: "rate_limit",
        started_at: "2026-11-08T10:00:00Z",
        finished_at: "2026-11-08T10:00:02Z",
        duration_ms: 2000,
        replay_safe: true,
        tokens: { context_used: null, context_window: null, input: 1000, output: 200, cache_read: 50, cache_write: 0 },
      },
      {
        seq: 2,
        reason: "fallback",
        target: "secondary",
        backend: "codex",
        model: "gpt-5",
        state: "succeeded",
        failure_kind: null,
        started_at: "2026-11-08T10:00:03Z",
        finished_at: "2026-11-08T10:00:05Z",
        duration_ms: 1500,
        replay_safe: false,
        tokens: { context_used: null, context_window: null, input: 800, output: 150, cache_read: 0, cache_write: 0 },
      },
    ],
  } as never;

  const { rerender } = render(<Harness detail={detail} events={[]} actions={null} />);
  fireEvent.click(screen.getByRole("tab", { name: "Attempts" }));
  const panel = screen.getByRole("tabpanel", { name: "Attempts" });
  expect(panel).toHaveTextContent("initial: primary");
  expect(panel).toHaveTextContent("fallback: secondary");
  expect(panel).toHaveTextContent("rate_limit");

  rerender(<Harness detail={{ id: "j2", state: "succeeded", prompt: "P", result: { text: "R" }, attempts: null } as never} events={[]} actions={null} initial="attempts" />);
  expect(screen.getByRole("tabpanel", { name: "Attempts" })).toHaveTextContent("No attempts recorded.");

  rerender(<Harness detail={{ id: "j3", state: "succeeded", prompt: "P", result: { text: "R" } } as never} events={[]} actions={null} initial="attempts" />);
  expect(screen.getByRole("tabpanel", { name: "Attempts" })).toHaveTextContent("No attempts recorded.");
});

it("parses reasoning in JobDetailSchema when set, empty, null, or omitted", () => {
  const base = {
    id: "j1",
    state: "succeeded",
    project_id: "p1",
    project_root: "/p",
    agent: "code-review",
    profile: "default",
    target: "t1",
    session: "s1",
    from_job: "",
    failure_kind: null,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    started_at: "2026-01-01T00:00:00Z",
    finished_at: "2026-01-01T00:01:00Z",
    prompt: "Check this",
    result: { text: "OK", error: null, failure_kind: null, model: "m1", duration_ms: 10, tokens: {} },
    pending_question: null,
  };
  expect(JobDetailSchema.parse({ ...base, reasoning: "high" }).reasoning).toBe("high");
  expect(JobDetailSchema.parse({ ...base, reasoning: "" }).reasoning).toBe("");
  expect(JobDetailSchema.parse({ ...base, reasoning: null }).reasoning).toBeNull();
  expect(JobDetailSchema.parse(base).reasoning).toBeUndefined();
});

it("shows a Reasoning row after Model in the Metadata tab with value or Not specified", () => {
  const base = {
    id: "j1",
    state: "succeeded",
    agent: "code-review",
    target: "t1",
    prompt: "The prompt",
    result: { text: "The answer", model: "m1", error: null },
  };
  const { rerender } = render(<Harness initial="metadata" detail={{ ...base, reasoning: "high" } as never} events={[]} actions={null} />);
  const panel = screen.getByRole("tabpanel", { name: "Metadata" });
  const terms = Array.from(panel.querySelectorAll("dt")).map((el) => el.textContent);
  const modelIndex = terms.indexOf("Model");
  expect(modelIndex).toBeGreaterThanOrEqual(0);
  expect(terms[modelIndex + 1]).toBe("Reasoning");
  const reasoningTerm = Array.from(panel.querySelectorAll("dt")).find((el) => el.textContent === "Reasoning");
  expect(reasoningTerm?.nextElementSibling).toHaveTextContent("high");

  for (const empty of ["", null, undefined]) {
    rerender(<Harness initial="metadata" detail={{ ...base, reasoning: empty } as never} events={[]} actions={null} />);
    const term = Array.from(screen.getByRole("tabpanel", { name: "Metadata" }).querySelectorAll("dt")).find((el) => el.textContent === "Reasoning");
    expect(term?.nextElementSibling).toHaveTextContent("Not specified");
  }
});

it("uses the job title as the heading and keeps the full job ID as secondary text", () => {
  const detail = { id: "abcdef1234567890", title: "plan-x · Phase 2: Add the parser", agent: "worker", state: "running", prompt: "P", result: { text: null } } as never;
  render(<Harness detail={detail} events={[]} actions={null} />);
  expect(screen.getByRole("heading", { level: 2, name: "plan-x · Phase 2: Add the parser" })).toBeInTheDocument();
  expect(screen.getByText("Job abcdef1234567890")).toBeInTheDocument();
});

it("falls back to the agent and short ID, or to the job ID alone, when the title is missing", () => {
  const { rerender } = render(
    <Harness detail={{ id: "abcdef1234567890", agent: "worker", state: "running", prompt: "P", result: { text: null } } as never} events={[]} actions={null} />,
  );
  expect(screen.getByRole("heading", { level: 2, name: "worker · abcdef12" })).toBeInTheDocument();
  expect(screen.getByText("Job abcdef1234567890")).toBeInTheDocument();
  rerender(<Harness detail={{ id: "abcdef1234567890", agent: null, state: "running", prompt: "P", result: { text: null } } as never} events={[]} actions={null} />);
  expect(screen.getByRole("heading", { level: 2, name: "Job abcdef1234567890" })).toBeInTheDocument();
  expect(screen.getAllByText("Job abcdef1234567890")).toHaveLength(1);
});

it("shows the title and host flag in the Metadata tab", () => {
  const detail = { id: "j1", title: "Fix it", host: true, state: "succeeded", prompt: "P", result: { text: "R" } } as never;
  render(<Harness initial="metadata" detail={detail} events={[]} actions={null} />);
  const panel = screen.getByRole("tabpanel", { name: "Metadata" });
  const value = (term: string) => Array.from(panel.querySelectorAll("dt")).find((el) => el.textContent === term)?.nextElementSibling;
  expect(value("Title")).toHaveTextContent("Fix it");
  expect(value("Host job")).toHaveTextContent("Yes");
});

it("summarizes the outcome, tests, changed files, and warnings from the transcript", () => {
  const detail = {
    id: "j1",
    state: "failed",
    failure_kind: "timeout",
    prompt: "P",
    result: { text: "Partial result\nmore", error: "Timed out after 600 s\ntraceback line" },
  } as never;
  const events = [
    { id: "tool-0", attempt: 1, kind: "tool", text: "Bash", state: "completed", input: { command: "uv run pytest -q" }, output: "2 failed, 3 passed" },
    { id: "tool-1", attempt: 1, kind: "tool", text: "Edit", state: "completed", input: { file_path: "src/a.py" } },
    { id: "notice-2", attempt: 1, kind: "notice", text: "rate limited", data: { level: "error" } },
  ];
  const status = { events: [], next: 3, has_more: false, available: true, state: "failed", terminal: true };
  render(<Harness detail={detail} events={events} actions={null} outputStatus={status} />);
  const summary = screen.getByRole("region", { name: "Summary" });
  expect(summary).toHaveTextContent("OutcomeFailed (timeout)");
  expect(summary).toHaveTextContent("Error: Timed out after 600 s");
  expect(summary).not.toHaveTextContent("traceback line");
  expect(summary).toHaveTextContent("Tests1 test run: 1 failed");
  expect(summary).toHaveTextContent("Changed files1 file");
  expect(summary).toHaveTextContent("Warnings1 warning");
  // The result preview and the source note sit behind the disclosure to keep the fixed header short.
  expect(summary).not.toHaveTextContent("Partial result");

  const toggle = screen.getByRole("button", { name: "Show details" });
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(toggle);
  expect(summary).toHaveTextContent(/Result:\s?Partial result/);
  expect(summary).toHaveTextContent("derived from the transcript.");
  expect(screen.getByRole("region", { name: "Tests" })).toHaveTextContent("Faileduv run pytest -q2 failed, 3 passed");
  expect(screen.getByRole("region", { name: "Changed files" })).toHaveTextContent("src/a.py");
  expect(screen.getByRole("region", { name: "Warnings" })).toHaveTextContent("rate limited");

  fireEvent.click(screen.getByRole("button", { name: "Open the Result tab" }));
  expect(screen.getByRole("tab", { name: "Result" })).toHaveAttribute("aria-selected", "true");
  fireEvent.click(screen.getByRole("button", { name: "Full error in Metadata" }));
  expect(screen.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");
});

it("shows explicit empty states and makes no test claim without transcript evidence", () => {
  const detail = { id: "j1", state: "failed", failure_kind: null, prompt: "P", result: { text: null, error: null } } as never;
  const events = [{ id: "tool-0", attempt: 1, kind: "tool", text: "Bash", state: "completed", input: { command: "pnpm test" }, output: "running suites" }];
  render(<Harness detail={detail} events={events} actions={null} outputStatus={{ events: [], next: 1, has_more: true, available: true, state: "failed", terminal: true }} />);
  const summary = screen.getByRole("region", { name: "Summary" });
  expect(summary).toHaveTextContent("Failed (failure kind not reported)");
  expect(summary).toHaveTextContent("No error text reported.");
  expect(summary).toHaveTextContent("Tests1 test run: 1 result not shown");
  expect(summary).toHaveTextContent("Changed filesNone found");
  expect(summary).not.toHaveTextContent("Passed");
  fireEvent.click(screen.getByRole("button", { name: "Show details" }));
  expect(summary).toHaveTextContent("more events have not loaded yet");
  expect(summary).toHaveTextContent("Result:No result text.");
  expect(screen.getByRole("region", { name: "Changed files" })).toHaveTextContent("None found in the transcript");
  expect(screen.getByRole("region", { name: "Warnings" })).toHaveTextContent("None found in the transcript");
  expect(screen.getByRole("region", { name: "Tests" })).toHaveTextContent("Result not shown");
});

it("shows Cancel and the host note for a running host job through the job detail context", () => {
  const actions = <JobActions jobId="j1" state="running" pendingQuestion={null} busy={false} onCancel={() => {}} onRetry={() => {}} onAnswer={() => {}} />;
  const { rerender } = render(<Harness detail={{ id: "j1", state: "running", host: true, prompt: "P", result: { text: null } } as never} events={[]} actions={actions} />);
  expect(screen.getByRole("button", { name: "Cancel job" })).toBeInTheDocument();
  expect(screen.getByText(/Coordinator session runs this host agent/)).toBeInTheDocument();
  rerender(<Harness detail={{ id: "j1", state: "running", host: false, prompt: "P", result: { text: null } } as never} events={[]} actions={actions} />);
  expect(screen.getByRole("button", { name: "Cancel job" })).toBeInTheDocument();
});

it("says the derived lists may grow while the job runs, and caps the fixed header so the transcript keeps room", () => {
  const { container } = render(<Harness detail={{ id: "j1", state: "running", prompt: "P", result: { text: null, error: null } } as never} events={[]} actions={null} />);
  fireEvent.click(screen.getByRole("button", { name: "Show details" }));
  expect(screen.getByRole("region", { name: "Summary" })).toHaveTextContent("so far; the job has not finished.");
  expect(screen.getByRole("region", { name: "Summary" })).toHaveTextContent("No result yet.");
  expect(container.querySelector('[data-slot="job-detail-header"]')).toHaveClass("max-h-[40%]", "overflow-y-auto");
});

it("shows the worker session next to the job ID with a Copy button", () => {
  const detail = {
    id: "abcdef1234567890",
    title: "Fix it",
    agent: "worker",
    state: "running",
    backend_session_id: "7b1e0d44-5c3a-4f1e-9d2b-0123456789ab",
    prompt: "P",
    result: { text: null },
  } as never;
  render(<Harness detail={detail} events={[]} actions={null} />);
  const session = screen.getByText("Session 7b1e0d44…");
  expect(session).toHaveAttribute("title", "7b1e0d44-5c3a-4f1e-9d2b-0123456789ab");
  expect(session).toHaveClass("break-all");
  expect(screen.getByRole("button", { name: "Copy session ID 7b1e0d44…" })).toBeInTheDocument();
  expect(screen.getByText("Job abcdef1234567890").closest("dl")).toContainElement(session);
});

it("says a daemon job has no recorded session, and shows nothing for a host job or an older server", () => {
  const base = { id: "j1", agent: "worker", state: "running", prompt: "P", result: { text: null } };
  const { rerender } = render(<Harness detail={{ ...base, backend_session_id: null } as never} events={[]} actions={null} />);
  expect(screen.getByText("Session not recorded")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Copy session ID/ })).toBeNull();
  rerender(<Harness detail={{ ...base, host: true, backend_session_id: null } as never} events={[]} actions={null} />);
  expect(screen.queryByText(/^Session [0-9a-f]|Session not recorded/)).toBeNull();
  rerender(<Harness detail={{ ...base, host: true, backend_session_id: "abc" } as never} events={[]} actions={null} />);
  expect(screen.queryByText(/^Session [0-9a-f]|Session not recorded/)).toBeNull();
  rerender(<Harness detail={base as never} events={[]} actions={null} />);
  expect(screen.queryByText(/^Session [0-9a-f]|Session not recorded/)).toBeNull();
});

it("shows the session, the reasoning level, and the ID in the header", () => {
  const { container } = render(
    <Harness
      detail={
        {
          id: "abcdef1234567890",
          title: "Fix it",
          agent: "consult",
          state: "running",
          session: "ses-42",
          effective_reasoning: "high",
          prompt: "P",
          result: { text: null },
        } as never
      }
      events={[]}
      actions={null}
    />,
  );
  const header = container.querySelector('[data-slot="job-detail-header"]') as HTMLElement;
  expect(header).toHaveTextContent("Job abcdef1234567890");
  expect(header).toHaveTextContent("Sessionses-42");
  expect(header).toHaveTextContent("Reasoninghigh");
});

it("links the header to the board of the job, only when it has one", () => {
  const detail = { id: "j1", state: "running", prompt: "P", result: { text: null } } as never;
  const onNavigate = vi.fn();
  const { container, rerender } = render(<Harness detail={detail} events={[]} actions={null} boardHref="/dashboard/boards/b1" onNavigate={onNavigate} />);
  const link = within(container.querySelector('[data-slot="job-detail-header"]') as HTMLElement).getByRole("link", { name: "Open board" });
  expect(link).toHaveAttribute("href", "/dashboard/boards/b1");
  fireEvent.click(link);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/boards/b1");
  rerender(<Harness detail={detail} events={[]} actions={null} boardHref={null} onNavigate={onNavigate} />);
  expect(screen.queryByRole("link", { name: "Open board" })).toBeNull();
});
