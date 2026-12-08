import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { ConsoleView } from "./ConsoleView";

it("renders job navigation, a resizable split pane, and an announcements region", () => {
  render(
    <ConsoleView
      jobs={[]}
      selectedId={null}
      onSelect={() => {}}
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
