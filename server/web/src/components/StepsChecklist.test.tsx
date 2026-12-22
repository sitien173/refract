import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { getJob } from "../api";
import { useJobDetail } from "../hooks/queries";
import { type EventSourceLike, useServerEvents } from "../hooks/useServerEvents";
import { settle } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { STEP_STATUS_CONFIG, StepList, StepsChecklist } from "./StepsChecklist";

const ALL_STATUS_STEPS = [
  { title: "Read existing code", status: "done" },
  { title: "Implement checklist", status: "in_progress" },
  { title: "Skip optional check", status: "skipped" },
  { title: "Investigate failure", status: "failed" },
  { title: "Rebuild bundle", status: "pending" },
] as const;

const SAMPLE_JOB_DETAIL = {
  id: "job-1",
  state: "running",
  project_id: null,
  project_root: null,
  agent: "worker-implement",
  profile: "default",
  target: "claude",
  session: "s1",
  from_job: "",
  failure_kind: null,
  created_at: "2026-12-07T00:00:00Z",
  updated_at: "2026-12-07T00:00:00Z",
  started_at: "2026-12-07T00:00:01Z",
  finished_at: null,
  prompt: "Run phase",
  result: {
    text: null,
    error: null,
    failure_kind: null,
    model: null,
    duration_ms: null,
    tokens: {},
  },
  pending_question: null,
};

class FakeSource implements EventSourceLike {
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  readyState = 1;
  close() {
    this.readyState = 2;
  }
  emit(payload: unknown) {
    this.onmessage?.({ data: JSON.stringify(payload) });
  }
}

function jsonResponse(body: unknown): Response {
  return { ok: true, status: 200, json: () => Promise.resolve(body) } as unknown as Response;
}

function LiveStepsHarness({ createSource, fetcher }: { createSource: (url: string) => EventSourceLike; fetcher: typeof fetch }) {
  useServerEvents(createSource);
  const query = useJobDetail("job-1", { load: (id, signal) => getJob(id, fetcher, signal) });
  return <StepsChecklist steps={query.data?.steps} />;
}

describe("StepsChecklist", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it.each([
    { label: "null", steps: null },
    { label: "undefined", steps: undefined },
    { label: "empty", steps: [] },
  ])("renders no checklist when steps is $label", ({ steps }) => {
    const { container } = render(<StepsChecklist steps={steps} />);
    expect(container).toBeEmptyDOMElement();
    expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();
    expect(screen.queryByRole("list")).toBeNull();
  });

  it("starts collapsed with a Steps done/total summary and renders all 5 statuses with 5 different icons when expanded", () => {
    render(<StepsChecklist steps={ALL_STATUS_STEPS} />);

    const region = screen.getByRole("region", { name: "Steps" });
    const details = region.querySelector("details");
    expect(details).not.toBeNull();
    expect(details).not.toHaveAttribute("open");

    const summary = details?.querySelector("summary");
    expect(summary).not.toBeNull();
    expect(summary).toHaveTextContent("Steps 1/5");

    if (summary) fireEvent.click(summary);
    if (details) details.open = true;

    const list = within(region).getByRole("list");
    expect(list).not.toHaveAttribute("aria-label");
    const items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(5);

    const expectedLabels = [
      ["Read existing code", "Done"],
      ["Implement checklist", "In progress"],
      ["Skip optional check", "Skipped"],
      ["Investigate failure", "Failed"],
      ["Rebuild bundle", "Pending"],
    ] as const;

    const iconNames = new Set<string>();
    const iconShapes = new Set<string>();

    items.forEach((item, index) => {
      const [title, statusLabel] = expectedLabels[index];
      expect(within(item).getByText(title)).toBeInTheDocument();

      const srLabel = item.querySelector(".sr-only");
      expect(srLabel).not.toBeNull();
      expect(srLabel).toHaveTextContent(statusLabel);

      const svg = item.querySelector("svg");
      expect(svg).not.toBeNull();
      expect(svg).toHaveAttribute("aria-hidden", "true");

      const lucideClass = Array.from(svg?.classList ?? []).find((name) => name.startsWith("lucide-") && name !== "lucide");
      expect(lucideClass).toBeDefined();
      if (lucideClass) iconNames.add(lucideClass);
      iconShapes.add(svg?.innerHTML ?? "");
    });

    expect(iconNames.size).toBe(5);
    expect(iconShapes.size).toBe(5);
  });

  it("renders duplicate step titles cleanly", () => {
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      render(
        <StepsChecklist
          steps={[
            { title: "Run tests", status: "done" },
            { title: "Run tests", status: "in_progress" },
          ]}
        />,
      );
      const region = screen.getByRole("region", { name: "Steps" });
      expect(region.querySelector("summary")).toHaveTextContent("Steps 1/2");
      const items = screen.getAllByRole("listitem");
      expect(items).toHaveLength(2);
      expect(errorSpy).not.toHaveBeenCalled();
    } finally {
      errorSpy.mockRestore();
    }
  });

  it("updates the summary count and steps live after a server steps event", async () => {
    vi.useFakeTimers();
    let currentSteps: { title: string; status: string }[] | null = null;
    const fetcher: typeof fetch = vi.fn().mockImplementation(() => Promise.resolve(jsonResponse({ ...SAMPLE_JOB_DETAIL, steps: currentSteps })));
    let source: FakeSource | null = null;
    const createSource = () => {
      source = new FakeSource();
      return source;
    };

    const queryClient = createTestQueryClient();
    render(<LiveStepsHarness createSource={createSource} fetcher={fetcher} />, { wrapper: createQueryWrapper(queryClient) });
    await settle();

    expect(screen.queryByRole("region", { name: "Steps" })).toBeNull();

    currentSteps = [
      { title: "Write tests", status: "done" },
      { title: "Build checklist", status: "in_progress" },
    ];
    act(() => source?.emit({ job_id: "job-1", kind: "steps" }));
    await settle();

    const region = screen.getByRole("region", { name: "Steps" });
    const details = region.querySelector("details");
    expect(details).not.toHaveAttribute("open");
    expect(details?.querySelector("summary")).toHaveTextContent("Steps 1/2");

    const list = within(region).getByRole("list");
    expect(list).not.toHaveAttribute("aria-label");
    let items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent("Done: Write tests");
    expect(items[1]).toHaveTextContent("In progress: Build checklist");

    currentSteps = [
      { title: "Write tests", status: "done" },
      { title: "Build checklist", status: "done" },
    ];
    act(() => source?.emit({ job_id: "job-1", kind: "steps" }));
    await settle();

    expect(details?.querySelector("summary")).toHaveTextContent("Steps 2/2");
    items = within(within(region).getByRole("list")).getAllByRole("listitem");
    expect(items[1]).toHaveTextContent("Done: Build checklist");
    expect(items[1]).not.toHaveTextContent("In progress");
  });

  it("exports STEP_STATUS_CONFIG and StepList for shared checklist rendering", () => {
    expect(Object.keys(STEP_STATUS_CONFIG)).toEqual(["pending", "in_progress", "done", "skipped", "failed"]);
    render(<StepList steps={ALL_STATUS_STEPS} />);
    const list = screen.getByRole("list");
    expect(within(list).getAllByRole("listitem")).toHaveLength(5);
  });

  it("renders optional per-step children inside that step item and leaves other items unchanged", () => {
    const { container } = render(<StepList steps={ALL_STATUS_STEPS} renderChildren={(step, index) => (index === 1 ? <p>{`child of ${step.title}`}</p> : null)} />);
    const items = within(screen.getByRole("list")).getAllByRole("listitem");
    expect(items).toHaveLength(5);
    expect(within(items[1]).getByText("child of Implement checklist")).toBeInTheDocument();
    expect(items[0]).not.toHaveTextContent("child of");
    expect(container.querySelectorAll("p")).toHaveLength(1);
    const plain = render(<StepList steps={ALL_STATUS_STEPS} />);
    expect(items[0].outerHTML).toBe(within(plain.container).getAllByRole("listitem")[0].outerHTML);
  });

  it("keeps the icon, label, and title of a step without children directly in the item", () => {
    render(<StepList steps={ALL_STATUS_STEPS} renderChildren={() => null} />);
    const item = within(screen.getByRole("list")).getAllByRole("listitem")[0];
    expect(item).toHaveAttribute("data-status", "done");
    expect(item.className).toBe("flex items-start gap-2");
    expect(Array.from(item.children).map((child) => child.tagName)).toEqual(["svg", "SPAN", "SPAN"]);
  });

  it("puts the icon and title in one non-wrapping row and renders children below that row", () => {
    render(<StepList steps={ALL_STATUS_STEPS} renderChildren={(step, index) => (index === 1 ? <p>{`child of ${step.title}`}</p> : null)} />);
    const item = within(screen.getByRole("list")).getAllByRole("listitem")[1];
    const title = within(item).getByText("Implement checklist");
    const row = title.parentElement as HTMLElement;
    expect(row).not.toBe(item);
    expect(row.parentElement).toBe(item);
    expect(row).toHaveClass("flex", "items-start", "gap-2");
    expect(row).not.toHaveClass("flex-wrap");
    expect(item).not.toHaveClass("flex-wrap");
    expect(row.querySelector("svg")).not.toBeNull();
    expect(row).toHaveTextContent("In progress: Implement checklist");
    const child = within(item).getByText("child of Implement checklist");
    expect(row.contains(child)).toBe(false);
    expect(row.nextElementSibling?.contains(child)).toBe(true);
    expect(row.nextElementSibling).toHaveClass("pl-6");
  });

  it("folds the leading done and skipped steps into one collapsed row when collapseCompleted is set", () => {
    render(<StepList steps={ALL_STATUS_STEPS} collapseCompleted />);
    const outer = screen.getAllByRole("list")[0];
    const rows = Array.from(outer.children);
    expect(rows).toHaveLength(5);
    expect(rows[0]).toHaveAttribute("data-completed-steps", "1");
    const details = rows[0].querySelector("details") as HTMLDetailsElement;
    expect(details.open).toBe(false);
    expect(details.querySelector("summary")).toHaveTextContent("Step 1 done");
    expect(details).toHaveTextContent("Done: Read existing code");
    expect(rows.slice(1).map((row) => row.getAttribute("data-status"))).toEqual(["in_progress", "skipped", "failed", "pending"]);

    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(details.open).toBe(true);
  });

  it("names a folded range with skipped steps as done or skipped and keeps a step with children visible", () => {
    const steps = [
      { title: "One", status: "done" },
      { title: "Two", status: "skipped" },
      { title: "Three", status: "done" },
      { title: "Four", status: "pending" },
    ] as const;
    const { rerender } = render(<StepList steps={steps} collapseCompleted />);
    expect(screen.getByText("Steps 1 to 3 done or skipped")).toBeInTheDocument();

    rerender(<StepList steps={steps} collapseCompleted renderChildren={(_step, index) => (index === 2 ? <p>jobs of Three</p> : null)} />);
    expect(screen.getByText("Steps 1 to 2 done or skipped")).toBeInTheDocument();
    const three = screen.getByText("jobs of Three").closest("li") as HTMLElement;
    expect(three.closest("details")).toBeNull();
  });

  it("renders no folded row without collapseCompleted or without a leading done step", () => {
    const { container, rerender } = render(<StepList steps={ALL_STATUS_STEPS} />);
    expect(container.querySelector("details")).toBeNull();
    rerender(<StepList steps={[{ title: "Start", status: "in_progress" }]} collapseCompleted />);
    expect(container.querySelector("details")).toBeNull();
  });
});
