import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createEvent, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ViewNav } from "./ViewNav";

it("renders a sticky translucent top bar with Overview, Jobs, Insights, Targets, and Usage links and no Board or Card links", () => {
  render(<ViewNav current="overview" onNavigate={vi.fn()} />);

  const header = screen.getByRole("banner");
  expect(header).toHaveClass("sticky", "top-0", "view-nav-bar");

  const nav = within(header).getByRole("navigation", { name: "Views" });
  const links = within(nav).getAllByRole("link");
  expect(links.map((link) => link.textContent)).toEqual(["Overview", "Jobs", "Insights", "Targets", "Usage"]);
  expect(links[0]).toHaveAttribute("href", "/dashboard/");
  expect(links[1]).toHaveAttribute("href", "/dashboard/jobs");
  expect(links[2]).toHaveAttribute("href", "/dashboard/insights");
  expect(links[3]).toHaveAttribute("href", "/dashboard/targets");
  expect(links[4]).toHaveAttribute("href", "/dashboard/usage");
  expect(within(nav).queryByRole("link", { name: /board|card/i })).not.toBeInTheDocument();
});

it("marks only the active view link with aria-current and applies pressable active scale classes", () => {
  const { rerender } = render(<ViewNav current="overview" onNavigate={vi.fn()} />);
  const overview = screen.getByRole("link", { name: "Overview" });
  const jobs = screen.getByRole("link", { name: "Jobs" });
  const insights = screen.getByRole("link", { name: "Insights" });
  const targets = screen.getByRole("link", { name: "Targets" });
  const usage = screen.getByRole("link", { name: "Usage" });

  expect(overview).toHaveAttribute("aria-current", "page");
  expect(jobs).not.toHaveAttribute("aria-current");
  expect(insights).not.toHaveAttribute("aria-current");
  expect(targets).not.toHaveAttribute("aria-current");
  expect(usage).not.toHaveAttribute("aria-current");
  for (const link of [overview, jobs, insights, targets, usage]) {
    expect(link).toHaveClass("active:scale-[0.97]", "motion-reduce:active:scale-100");
  }

  rerender(<ViewNav current="console" onNavigate={vi.fn()} />);
  expect(jobs).toHaveAttribute("aria-current", "page");
  expect(overview).not.toHaveAttribute("aria-current");
  expect(insights).not.toHaveAttribute("aria-current");
  expect(targets).not.toHaveAttribute("aria-current");
  expect(usage).not.toHaveAttribute("aria-current");

  rerender(<ViewNav current="insights" onNavigate={vi.fn()} />);
  expect(insights).toHaveAttribute("aria-current", "page");
  expect(overview).not.toHaveAttribute("aria-current");
  expect(jobs).not.toHaveAttribute("aria-current");
  expect(targets).not.toHaveAttribute("aria-current");
  expect(usage).not.toHaveAttribute("aria-current");

  rerender(<ViewNav current="targets" onNavigate={vi.fn()} />);
  expect(targets).toHaveAttribute("aria-current", "page");
  expect(overview).not.toHaveAttribute("aria-current");
  expect(jobs).not.toHaveAttribute("aria-current");
  expect(insights).not.toHaveAttribute("aria-current");
  expect(usage).not.toHaveAttribute("aria-current");

  rerender(<ViewNav current="usage" onNavigate={vi.fn()} />);
  expect(usage).toHaveAttribute("aria-current", "page");
  expect(overview).not.toHaveAttribute("aria-current");
  expect(jobs).not.toHaveAttribute("aria-current");
  expect(insights).not.toHaveAttribute("aria-current");
  expect(targets).not.toHaveAttribute("aria-current");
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
      <ViewNav current="console" onNavigate={onNavigate} />
    </div>,
  );

  const targets = screen.getByRole("link", { name: "Targets" });
  const plainClick = createEvent.click(targets, { button: 0 });
  fireEvent(targets, plainClick);
  expect(parentSawDefaultPrevented).toBe(true);
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/targets");

  onNavigate.mockClear();
  parentSawDefaultPrevented = null;
  const modifiedClick = createEvent.click(targets, { button: 0, ctrlKey: true });
  fireEvent(targets, modifiedClick);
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
