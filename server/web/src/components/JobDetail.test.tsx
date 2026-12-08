import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { expect, it } from "vitest";
import { JobDetailSchema } from "../api";
import type { DashboardTab } from "../router";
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
  expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["Transcript", "Prompt", "Result", "Metadata"]);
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
});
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

it("compensates scrollTop when steps arrive above a scrolled view without shifting on job switch", () => {
  const base = { id: "j1", state: "running", prompt: "P", result: { text: null } };
  const { container, rerender } = render(
    <div style={{ overflowY: "auto" }}>
      <Harness detail={{ ...base, steps: null } as never} events={[]} actions={null} />
    </div>,
  );
  const scroller = container.firstElementChild as HTMLDivElement;
  Object.defineProperty(scroller, "scrollHeight", { value: 1200, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { value: 400, configurable: true });
  scroller.scrollTop = 500;
  scroller.getBoundingClientRect = () => ({ top: 0, bottom: 400, left: 0, right: 600, width: 600, height: 400, x: 0, y: 0, toJSON: () => ({}) });

  const tabsRoot = container.querySelector('[data-slot="tabs"]');
  const slot = tabsRoot?.previousElementSibling as HTMLDivElement;
  expect(slot).not.toBeNull();
  let slotHeight = 0;
  slot.getBoundingClientRect = () => ({ top: -200, bottom: -200 + slotHeight, left: 0, right: 600, width: 600, height: slotHeight, x: 0, y: -200, toJSON: () => ({}) });

  slotHeight = 180;
  rerender(
    <div style={{ overflowY: "auto" }}>
      <Harness detail={{ ...base, steps: [{ title: "Step one", status: "in_progress" }] } as never} events={[]} actions={null} />
    </div>,
  );
  expect(scroller.scrollTop).toBe(680);

  slotHeight = 0;
  rerender(
    <div style={{ overflowY: "auto" }}>
      <Harness detail={{ ...base, id: "j2", steps: null } as never} events={[]} actions={null} />
    </div>,
  );
  expect(scroller.scrollTop).toBe(680);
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
