import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { type CardsResponse, DashboardApiError, type JobDetail } from "../api";
import { ThemeProvider, useTheme } from "../lib/theme";
import { settle } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { CommandPalette } from "./CommandPalette";

const sampleCards: CardsResponse = {
  cards: [
    {
      id: "card-1",
      project_id: "proj-a",
      project_root: "/repo/alpha",
      title: "Phase 3 Keyboard Layer",
      state: "in_progress",
      job_ids: [],
      created_at: "2026-12-06T00:00:00Z",
      updated_at: "2026-12-06T01:00:00Z",
    },
    {
      id: "card-2",
      project_id: "",
      project_root: "",
      title: "Unscoped Card",
      state: "todo",
      job_ids: [],
      created_at: "2026-12-06T00:00:00Z",
      updated_at: "2026-12-06T01:00:00Z",
    },
  ],
  truncated: false,
  options: { projects: [{ id: "proj-a", root: "/repo/alpha" }] },
};

const sampleJob = (id: string): JobDetail =>
  ({
    id,
    state: "succeeded",
    project_id: "proj-a",
    project_root: "/repo/alpha",
    agent: "consult",
    profile: "default",
    target: "local",
    session: id,
    from_job: "",
    failure_kind: null,
    created_at: "2026-12-06T00:00:00Z",
    updated_at: "2026-12-06T01:00:00Z",
    started_at: "2026-12-06T00:00:01Z",
    finished_at: "2026-12-06T00:00:05Z",
    prompt: "p",
    result: { text: "r", error: null, failure_kind: null, model: null, duration_ms: null, tokens: {} },
    pending_question: null,
  }) as JobDetail;

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function renderPalette(overrides: Partial<React.ComponentProps<typeof CommandPalette>> = {}) {
  const queryClient = createTestQueryClient();
  const props: React.ComponentProps<typeof CommandPalette> = {
    open: true,
    onOpenChange: vi.fn(),
    onNavigate: vi.fn(),
    onSelectTheme: vi.fn(),
    loadJob: vi.fn((id: string) => Promise.resolve(sampleJob(id))),
    loadCards: vi.fn(() => Promise.resolve(sampleCards)),
    ...overrides,
  };
  const view = render(<CommandPalette {...props} />, { wrapper: createQueryWrapper(queryClient) });
  return { ...view, props };
}

it("renders nothing and skips loading cards while closed", async () => {
  const loadCards = vi.fn(() => Promise.resolve(sampleCards));
  renderPalette({ open: false, loadCards });
  await settle();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(loadCards).not.toHaveBeenCalled();
});

it("navigates to views with hints from the binding table and sets theme preferences", async () => {
  const onNavigate = vi.fn();
  const onSelectTheme = vi.fn();
  const onOpenChange = vi.fn();
  renderPalette({ onNavigate, onSelectTheme, onOpenChange });
  await settle(20);

  const dialog = screen.getByRole("dialog", { name: "Command palette" });
  expect(within(dialog).getByRole("option", { name: /Go to Live.*g l/i })).toBeInTheDocument();
  expect(within(dialog).getByRole("option", { name: /Go to Jobs.*g j/i })).toBeInTheDocument();
  expect(within(dialog).getByRole("option", { name: /Go to Board.*g b/i })).toBeInTheDocument();

  fireEvent.click(within(dialog).getByRole("option", { name: /Go to Board/i }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/board");
  expect(onOpenChange).toHaveBeenCalledWith(false);

  fireEvent.click(within(dialog).getByRole("option", { name: /Set theme to Dark/i }));
  expect(onSelectTheme).toHaveBeenCalledWith("dark");
  expect(onOpenChange).toHaveBeenCalledTimes(2);
});

it("opens a job by ID and shows 'No job matches this ID' while staying open on 404", async () => {
  const onNavigate = vi.fn();
  const onOpenChange = vi.fn();
  const loadJob = vi.fn((id: string) => {
    if (id === "job-42") return Promise.resolve(sampleJob(id));
    return Promise.reject(new DashboardApiError("Job not found", 404, "unknown_job"));
  });
  renderPalette({ onNavigate, onOpenChange, loadJob });
  await settle(20);

  const input = screen.getByRole("combobox", { name: "Command palette" });
  fireEvent.change(input, { target: { value: "missing-999" } });
  await settle();
  fireEvent.keyDown(input, { key: "Enter" });
  await settle();

  expect(loadJob).toHaveBeenCalledWith("missing-999", expect.any(AbortSignal));
  expect(screen.getByRole("alert")).toHaveTextContent("No job matches this ID");
  expect(onOpenChange).not.toHaveBeenCalledWith(false);
  expect(onNavigate).not.toHaveBeenCalled();
  expect(input).toHaveValue("missing-999");

  fireEvent.change(input, { target: { value: "job-42" } });
  await settle();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  fireEvent.keyDown(input, { key: "Enter" });
  await settle();
  expect(loadJob).toHaveBeenCalledWith("job-42", expect.any(AbortSignal));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/job-42");
  expect(onOpenChange).toHaveBeenCalledWith(false);
});

it("searches cards by title and navigates with project when present", async () => {
  const onNavigate = vi.fn();
  const onOpenChange = vi.fn();
  renderPalette({ onNavigate, onOpenChange });
  await settle(20);

  const input = screen.getByRole("combobox", { name: "Command palette" });
  fireEvent.change(input, { target: { value: "Keyboard Layer" } });
  await settle();

  fireEvent.click(screen.getByRole("option", { name: /Phase 3 Keyboard Layer/ }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/board?project=proj-a&card=card-1");
  expect(onOpenChange).toHaveBeenCalledWith(false);

  fireEvent.change(input, { target: { value: "Unscoped" } });
  await settle();
  fireEvent.click(screen.getByRole("option", { name: /Unscoped Card/ }));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/board?card=card-2");
});

function PaletteFocusHarness() {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button type="button" onClick={() => setOpen(true)}>
        Open palette
      </button>
      <CommandPalette
        open={open}
        onOpenChange={setOpen}
        onNavigate={vi.fn()}
        onSelectTheme={vi.fn()}
        loadJob={vi.fn((id: string) => Promise.resolve(sampleJob(id)))}
        loadCards={vi.fn(() => Promise.resolve(sampleCards))}
      />
    </div>
  );
}

it("focuses the command input on open and returns focus to the prior element on Escape", async () => {
  const queryClient = createTestQueryClient();
  render(<PaletteFocusHarness />, { wrapper: createQueryWrapper(queryClient) });
  const trigger = screen.getByRole("button", { name: "Open palette" });
  trigger.focus();
  fireEvent.click(trigger);
  await settle(20);

  const input = screen.getByRole("combobox", { name: "Command palette" });
  expect(input).toHaveFocus();

  fireEvent.keyDown(input, { key: "Escape" });
  await settle(20);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(trigger).toHaveFocus();
});

function ThemePaletteHarness() {
  const [open, setOpen] = useState(false);
  const { theme } = useTheme();
  return (
    <div>
      <output aria-label="Active theme">{theme}</output>
      <button type="button" onClick={() => setOpen(true)}>
        Open palette
      </button>
      <CommandPalette open={open} onOpenChange={setOpen} onNavigate={vi.fn()} loadCards={vi.fn().mockResolvedValue(sampleCards)} />
    </div>
  );
}

it("updates shared ThemeProvider state when onSelectTheme is omitted", async () => {
  const queryClient = createTestQueryClient();
  render(
    <ThemeProvider>
      <ThemePaletteHarness />
    </ThemeProvider>,
    { wrapper: createQueryWrapper(queryClient) },
  );
  expect(screen.getByRole("status", { name: "Active theme" })).toHaveTextContent("system");

  fireEvent.click(screen.getByRole("button", { name: "Open palette" }));
  await settle(20);
  fireEvent.click(screen.getByRole("option", { name: /Set theme to Light/i }));
  await settle(20);

  expect(screen.getByRole("status", { name: "Active theme" })).toHaveTextContent("light");
  expect(document.documentElement.getAttribute("data-theme")).toBe("light");
});

it("puts Open job first when a query looks like a job ID even if a card also matches, while keeping view names, theme words, and multi-word queries ahead of Open job", async () => {
  const onNavigate = vi.fn();
  const onSelectTheme = vi.fn();
  const loadJob = vi.fn((id: string) => Promise.resolve(sampleJob(id)));
  renderPalette({ onNavigate, onSelectTheme, loadJob });
  await settle(20);

  const input = screen.getByRole("combobox", { name: "Command palette" });

  // "alpha" matches sampleCards[0] (project_root /repo/alpha) AND looks like a job ID (no spaces, not a view/theme word).
  fireEvent.change(input, { target: { value: "alpha" } });
  await settle();
  const optionsForJobId = screen.getAllByRole("option");
  expect(optionsForJobId[0]).toHaveTextContent("Open job alpha");
  fireEvent.keyDown(input, { key: "Enter" });
  await settle();
  expect(loadJob).toHaveBeenCalledWith("alpha", expect.any(AbortSignal));
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/jobs/alpha");

  // View name keeps Go to Board first.
  onNavigate.mockClear();
  loadJob.mockClear();
  fireEvent.change(input, { target: { value: "board" } });
  await settle();
  expect(screen.getAllByRole("option")[0]).toHaveTextContent("Go to Board");
  fireEvent.keyDown(input, { key: "Enter" });
  await settle();
  expect(loadJob).not.toHaveBeenCalled();
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/board");

  // Theme word keeps Set theme to Dark first.
  onSelectTheme.mockClear();
  fireEvent.change(input, { target: { value: "dark" } });
  await settle();
  expect(screen.getAllByRole("option")[0]).toHaveTextContent("Set theme to Dark");
  fireEvent.keyDown(input, { key: "Enter" });
  await settle();
  expect(loadJob).not.toHaveBeenCalled();
  expect(onSelectTheme).toHaveBeenCalledWith("dark");

  // Multi-word query keeps matching card first.
  onNavigate.mockClear();
  fireEvent.change(input, { target: { value: "Keyboard Layer" } });
  await settle();
  expect(screen.getAllByRole("option")[0]).toHaveTextContent("Phase 3 Keyboard Layer");
  fireEvent.keyDown(input, { key: "Enter" });
  await settle();
  expect(loadJob).not.toHaveBeenCalled();
  expect(onNavigate).toHaveBeenCalledWith("/dashboard/board?project=proj-a&card=card-1");
});
