import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createEvent, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ViewNav } from "./ViewNav";

it("renders a sticky translucent top bar with the Overview, Jobs, and Boards links and no removed view links", () => {
  render(<ViewNav current="overview" onNavigate={vi.fn()} />);

  const header = screen.getByRole("banner");
  expect(header).toHaveClass("sticky", "top-0", "view-nav-bar");

  const nav = within(header).getByRole("navigation", { name: "Views" });
  const links = within(nav).getAllByRole("link");
  expect(links.map((link) => link.textContent)).toEqual(["Overview", "Jobs", "Boards", "Memory"]);
  expect(links[0]).toHaveAttribute("href", "/dashboard/");
  expect(links[1]).toHaveAttribute("href", "/dashboard/jobs");
  expect(links[2]).toHaveAttribute("href", "/dashboard/boards");
  expect(header).toHaveClass("lg:fixed", "lg:left-0", "lg:w-56");
  for (const name of ["Insights", "Targets", "Usage", /card/i]) {
    expect(within(nav).queryByRole("link", { name })).not.toBeInTheDocument();
  }
});

it("marks only the active view link with aria-current and applies pressable active scale classes", () => {
  const { rerender } = render(<ViewNav current="overview" onNavigate={vi.fn()} />);
  const overview = screen.getByRole("link", { name: "Overview" });
  const jobs = screen.getByRole("link", { name: "Jobs" });

  expect(overview).toHaveAttribute("aria-current", "page");
  expect(jobs).not.toHaveAttribute("aria-current");
  for (const link of [overview, jobs]) {
    expect(link).toHaveClass("active:scale-[0.97]", "motion-reduce:active:scale-100");
  }

  rerender(<ViewNav current="console" onNavigate={vi.fn()} />);
  expect(jobs).toHaveAttribute("aria-current", "page");
  expect(overview).not.toHaveAttribute("aria-current");

  rerender(<ViewNav current="boards" onNavigate={vi.fn()} />);
  expect(screen.getByRole("link", { name: "Boards" })).toHaveAttribute("aria-current", "page");
  expect(overview).not.toHaveAttribute("aria-current");
  expect(jobs).not.toHaveAttribute("aria-current");
});

it("navigates in-app without a full page reload on plain clicks and allows modifier clicks", () => {
  const onNavigate = vi.fn();
  let parentSawDefaultPrevented: boolean | null = null;
  render(
    // biome-ignore lint/a11y/noStaticElementInteractions: test wrapper observes click bubbling after ViewNav handles the link click
    // biome-ignore lint/a11y/useKeyWithClickEvents: test wrapper observes click bubbling after ViewNav handles the link click
    <div
      onClick={(e) => {
        parentSawDefaultPrevented = e.defaultPrevented;
        e.preventDefault();
      }}
    >
      <ViewNav current="overview" onNavigate={onNavigate} />
    </div>,
  );

  const jobs = screen.getByRole("link", { name: "Jobs" });
  const plainClick = createEvent.click(jobs, { button: 0 });
  fireEvent(jobs, plainClick);
  expect(parentSawDefaultPrevented).toBe(true);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs");

  onNavigate.mockClear();
  parentSawDefaultPrevented = null;
  const modifiedClick = createEvent.click(jobs, { button: 0, ctrlKey: true });
  fireEvent(jobs, modifiedClick);
  expect(parentSawDefaultPrevented).toBe(false);
  expect(onNavigate).not.toHaveBeenCalled();
});

it("shows Live or Reconnecting as visible text inside the live updates status indicator", () => {
  const { rerender } = render(<ViewNav current="console" connectionState="reconnecting" onNavigate={vi.fn()} />);

  const status = screen.getByRole("status", { name: "Live updates" });
  expect(status).toHaveTextContent("Reconnecting");
  expect(status).not.toHaveTextContent("Live");

  rerender(<ViewNav current="console" connectionState="live" onNavigate={vi.fn()} />);
  expect(status).toHaveTextContent("Live");
  expect(status).not.toHaveTextContent("Reconnecting");
});

it("renders trailing content inside the header before the Live updates indicator", () => {
  render(<ViewNav current="overview" connectionState="live" onNavigate={vi.fn()} trailing={<section aria-label="Quota summary">Quota strip</section>} />);

  const header = screen.getByRole("banner");
  const trailing = within(header).getByRole("region", { name: "Quota summary" });
  const status = within(header).getByRole("status", { name: "Live updates" });
  expect(trailing.compareDocumentPosition(status) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("defines theme status tokens plus reduced-transparency and reduced-motion press rules in globals.css", () => {
  const css = readFileSync(resolve(process.cwd(), "src/styles/globals.css"), "utf8");
  expect(css).toMatch(/--color-success:\s*#[0-9a-f]{6};/i);
  expect(css).toMatch(/--color-warning:\s*#[0-9a-f]{6};/i);
  expect(css).toMatch(/\.view-nav-bar\s*\{[\s\S]*?backdrop-filter:/);
  expect(css).toMatch(
    /@media\s*\(prefers-reduced-transparency:\s*reduce\)\s*\{[\s\S]*?\.view-nav-bar\s*\{[\s\S]*?background:\s*var\(--color-card\);[\s\S]*?backdrop-filter:\s*none;/,
  );
  expect(css).toMatch(/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{[\s\S]*?\.view-nav-link:active[\s\S]*?scale:\s*1;/);
});

it("shows no Log out control unless a logout handler is given", () => {
  render(<ViewNav current="overview" onNavigate={vi.fn()} />);
  expect(screen.queryByRole("button", { name: "Log out" })).not.toBeInTheDocument();
});

it("shows a Log out button in the header that calls the handler and disables while logging out", () => {
  const onLogout = vi.fn();
  const { rerender } = render(<ViewNav current="overview" onNavigate={vi.fn()} onLogout={onLogout} />);
  const button = within(screen.getByRole("banner")).getByRole("button", { name: "Log out" });
  expect(button).toBeEnabled();
  fireEvent.click(button);
  expect(onLogout).toHaveBeenCalledTimes(1);

  rerender(<ViewNav current="overview" onNavigate={vi.fn()} onLogout={onLogout} loggingOut />);
  expect(screen.getByRole("button", { name: "Log out" })).toBeDisabled();
});

it("shows the waiting count beside the Overview link and not inside it", () => {
  const { rerender } = render(<ViewNav current="console" onNavigate={vi.fn()} attentionCount={2} />);
  const nav = screen.getByRole("navigation", { name: "Views" });
  expect(
    within(nav)
      .getAllByRole("link")
      .map((link) => link.textContent),
  ).toEqual(["Overview", "Jobs", "Boards", "Memory"]);
  const count = within(nav).getByText("2");
  expect(count).toHaveTextContent("2 waiting");
  expect(within(nav).getByRole("link", { name: "Overview" })).not.toContainElement(count);
  expect(within(nav).getByRole("link", { name: "Overview" }).compareDocumentPosition(count) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  rerender(<ViewNav current="console" onNavigate={vi.fn()} attentionCount={0} />);
  expect(nav).toHaveTextContent(/^OverviewJobsBoardsMemory$/);
});
