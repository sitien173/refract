import { fireEvent, render, screen } from "@testing-library/react";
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
