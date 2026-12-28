import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ConsoleView, type ConsoleViewProps } from "./ConsoleView";

afterEach(() => vi.unstubAllGlobals());

const narrowProps: ConsoleViewProps = {
  jobs: [],
  selectedId: null,
  onSelect: () => {},
  onBack: () => {},
  filters: {},
  options: { states: [], projects: [], agents: [], targets: [] },
  onFilter: () => {},
  detail: null,
  events: [],
  tab: "transcript",
  onTabChange: () => {},
  actions: null,
  announcement: "Retry started",
};

const stubNarrowScreen = () => vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));

it("renders job navigation, a resizable split pane, and an announcements region", () => {
  render(
    <ConsoleView
      jobs={[]}
      selectedId={null}
      onSelect={() => {}}
      onBack={() => {}}
      filters={{}}
      options={{ states: [], projects: [], agents: [], targets: [] }}
      onFilter={() => {}}
      detail={null}
      events={[]}
      tab="transcript"
      onTabChange={() => {}}
      actions={null}
      announcement="Retry started"
    />,
  );
  expect(screen.getByRole("region", { name: "Job console" })).toBeInTheDocument();
  expect(screen.getByRole("navigation", { name: "Jobs" })).toBeInTheDocument();
  expect(screen.getByRole("separator", { name: "Resize job list and detail" })).toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent("Retry started");
});

it("uses a fixed-frame flex layout where only the job list panel scrolls at the console level", () => {
  const { container } = render(
    <ConsoleView
      jobs={[]}
      selectedId={null}
      onSelect={() => {}}
      onBack={() => {}}
      filters={{}}
      options={{ states: [], projects: [], agents: [], targets: [] }}
      onFilter={() => {}}
      detail={null}
      events={[]}
      tab="transcript"
      onTabChange={() => {}}
      actions={null}
      announcement=""
    />,
  );

  const consoleRegion = screen.getByRole("region", { name: "Job console" });
  expect(consoleRegion).toHaveClass("flex-1", "min-h-0");

  const filtersRow = consoleRegion.firstElementChild as HTMLElement;
  expect(filtersRow).toHaveClass("shrink-0");
  expect(filtersRow).toContainElement(screen.getByLabelText("Search"));
  expect(filtersRow).toContainElement(screen.getByRole("switch", { name: "Show dismissed" }));
  expect(filtersRow).toContainElement(screen.getByRole("switch", { name: "Show removed worktrees" }));

  const panelGroup = container.querySelector("[data-panel-group]");
  expect(panelGroup).not.toBeNull();
  expect(panelGroup).not.toHaveClass("min-h-[70vh]");
  expect(panelGroup?.parentElement).toHaveClass("flex-1", "min-h-80");

  const listPanel = screen.getByRole("navigation", { name: "Jobs" }).parentElement;
  expect(listPanel).toHaveClass("overflow-y-auto", "min-h-0");

  const detailPanel = screen.getByRole("region", { name: "Job detail" }).parentElement;
  expect(detailPanel).toHaveClass("overflow-hidden", "min-h-0");
  expect(detailPanel).not.toHaveClass("overflow-y-auto");

  expect(screen.getByRole("status", { name: "Announcements" })).toHaveClass("shrink-0");
});

it("shows one column on a narrow screen without a selected job: collapsed filters, the job list, and announcements", () => {
  stubNarrowScreen();
  render(<ConsoleView {...narrowProps} filters={{ state: "failed", q: "" }} />);
  const summary = screen.getByText("Filters (1)");
  expect(summary.tagName).toBe("SUMMARY");
  expect(summary.closest("details")).toContainElement(screen.getByLabelText("Search"));
  expect(screen.getByRole("navigation", { name: "Jobs" })).toBeInTheDocument();
  expect(screen.queryByRole("separator", { name: "Resize job list and detail" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "All jobs" })).not.toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent("Retry started");
});

it("shows only the job detail and an All jobs button on a narrow screen with a selected job", () => {
  stubNarrowScreen();
  const onBack = vi.fn();
  render(<ConsoleView {...narrowProps} selectedId="job-1" onBack={onBack} />);
  expect(screen.getByRole("region", { name: "Job detail" })).toBeInTheDocument();
  expect(screen.queryByRole("navigation", { name: "Jobs" })).not.toBeInTheDocument();
  expect(screen.queryByText("Filters")).not.toBeInTheDocument();
  expect(screen.getByRole("status", { name: "Announcements" })).toHaveTextContent("Retry started");
  fireEvent.click(screen.getByRole("button", { name: "All jobs" }));
  expect(onBack).toHaveBeenCalledTimes(1);
});

it("splits at 768 px and saves the split size", () => {
  const queries: string[] = [];
  vi.stubGlobal("matchMedia", (query: string) => {
    queries.push(query);
    return { matches: true, media: query, addEventListener() {}, removeEventListener() {} };
  });
  // The library writes only after a layout change, so this checks that it reads the saved layout.
  const getItem = vi.spyOn(Storage.prototype, "getItem");
  render(<ConsoleView {...narrowProps} />);
  expect(queries).toContain("(min-width: 48rem)");
  expect(getItem).toHaveBeenCalledWith("react-resizable-panels:refract-console-split");
  getItem.mockRestore();
});

const job = (id: string, state: string) => ({ id, state, agent: "worker", target: "e2e", title: `Title ${id}`, finished_at: "2026-12-08T09:00:00Z" });
const overview = (active: unknown[], failures: unknown[]) =>
  ({ now: "2026-12-08T10:00:00Z", counts: { running: 0, queued: 0 }, active, recent_failures: { since: "2026-12-07T10:00:00Z", count: failures.length, jobs: failures } }) as never;

it("lists at most 5 running jobs and recent failures while no job is selected", () => {
  const onSelect = vi.fn();
  const running = Array.from({ length: 7 }, (_, i) => job(`run-${i}`, "running"));
  render(<ConsoleView {...narrowProps} onSelect={onSelect} overview={overview([...running, job("queued-1", "queued")], [job("fail-1", "failed")])} />);

  const detail = screen.getByRole("region", { name: "Job detail" });
  expect(detail).toHaveTextContent("Select a job to view its details.");
  expect(within(within(detail).getByRole("list", { name: "Running jobs" })).getAllByRole("link")).toHaveLength(5);
  const failed = within(within(detail).getByRole("list", { name: "Recent failures" })).getByRole("link", { name: "Title fail-1" });
  expect(failed).toHaveAttribute("href", "/dashboard/jobs/fail-1");
  fireEvent.click(failed);
  expect(onSelect).toHaveBeenCalledWith("fail-1");
});

it("shows one line for each empty list", () => {
  render(<ConsoleView {...narrowProps} overview={overview([], [])} />);
  expect(screen.getByText("No jobs are running.")).toBeInTheDocument();
  expect(screen.getByText("No failures in the last 24 hours.")).toBeInTheDocument();
});
