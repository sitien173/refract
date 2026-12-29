import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { JobPage } from "../api";
import { contrastRatio } from "../lib/contrast";
import { settle } from "../test/async";
import { JobFilters } from "./JobFilters";

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const choose = (option: HTMLElement) => {
  fireEvent.pointerDown(option);
  fireEvent.mouseDown(option);
  fireEvent.pointerUp(option);
  fireEvent.mouseUp(option);
  fireEvent.click(option);
};

const legacyOptions: JobPage["options"] = {
  states: ["all"],
  projects: [{ id: "all", root: "/workspace/all" }],
  agents: [],
  targets: [],
};

const repoOptions: JobPage["options"] = {
  states: ["running"],
  projects: [
    { id: "p-main", root: "/work/refract" },
    { id: "p-feat", root: "/work/refract/.claude/worktrees/feat" },
    { id: "p-gone", root: "/work/refract/.claude/worktrees/old-wt" },
  ],
  repos: [
    {
      root: "/work/refract",
      worktrees: [
        { project_id: "p-main", root: "/work/refract", branch: "main", removed: false },
        { project_id: "p-feat", root: "/work/refract/.claude/worktrees/feat", branch: "feat/ui", removed: false },
        { project_id: "p-gone", root: "/work/refract/.claude/worktrees/old-wt", branch: "", removed: true },
      ],
    },
  ],
  agents: ["worker-implement"],
  targets: ["codex-main"],
};

it("lists repositories with indented worktrees, sets repo while clearing project, and sets project while clearing repo", async () => {
  const onChange = vi.fn();
  const { rerender } = render(<JobFilters filters={{ project: "p-main" }} options={repoOptions} onChange={onChange} />);

  const trigger = screen.getByRole("combobox", { name: "Filter by repository" });
  expect(trigger).toHaveTextContent("main");

  fireEvent.click(trigger);
  await settle(300);

  const repoOption = screen.getByRole("option", { name: "/work/refract" });
  const featOption = screen.getByRole("option", { name: "feat/ui" });
  const removedOption = screen.getByRole("option", { name: "old-wt (Removed)" });
  expect(repoOption).not.toHaveClass("pl-6");
  expect(featOption).toHaveClass("pl-6");
  expect(removedOption).toHaveClass("pl-6");

  // Selecting a repository clears project and sets repo.
  choose(repoOption);
  expect(onChange).toHaveBeenNthCalledWith(1, "project", "");
  expect(onChange).toHaveBeenNthCalledWith(2, "repo", "/work/refract");

  // Selecting a worktree clears repo and sets project.
  onChange.mockClear();
  rerender(<JobFilters filters={{ repo: "/work/refract" }} options={repoOptions} onChange={onChange} />);
  expect(screen.getByRole("combobox", { name: "Filter by repository" })).toHaveTextContent("/work/refract");

  fireEvent.click(screen.getByRole("combobox", { name: "Filter by repository" }));
  await settle(300);
  choose(screen.getByRole("option", { name: "feat/ui" }));
  expect(onChange).toHaveBeenNthCalledWith(1, "repo", "");
  expect(onChange).toHaveBeenNthCalledWith(2, "project", "p-feat");

  // Clearing back to All repositories clears the active filter.
  onChange.mockClear();
  rerender(<JobFilters filters={{ repo: "/work/refract" }} options={repoOptions} onChange={onChange} />);
  fireEvent.click(screen.getByRole("combobox", { name: "Filter by repository" }));
  await settle(300);
  choose(screen.getByRole("option", { name: "All repositories" }));
  expect(onChange).toHaveBeenCalledWith("repo", "");
});

it("falls back to options.projects when repos is absent and keeps an ID of all distinct from the null item", async () => {
  const onChange = vi.fn();
  const consoleError = vi.spyOn(console, "error");
  const { rerender } = render(<JobFilters filters={{}} options={legacyOptions} onChange={onChange} />);

  const trigger = screen.getByRole("combobox", { name: "Filter by repository" });
  expect(trigger).toHaveTextContent("All repositories");
  fireEvent.click(trigger);
  await settle(300);
  choose(screen.getByRole("option", { name: "/workspace/all" }));
  expect(onChange).toHaveBeenCalledWith("repo", "");
  expect(onChange).toHaveBeenCalledWith("project", "all");
  expect(consoleError.mock.calls.flat().join(" ")).not.toMatch(/same key/);
  consoleError.mockRestore();

  onChange.mockClear();
  rerender(<JobFilters filters={{ project: "all" }} options={legacyOptions} onChange={onChange} />);
  expect(screen.getByRole("combobox", { name: "Filter by repository" })).toHaveTextContent("/workspace/all");
  fireEvent.click(screen.getByRole("combobox", { name: "Filter by repository" }));
  await settle(300);
  choose(screen.getByRole("option", { name: "All repositories" }));
  expect(onChange).toHaveBeenCalledWith("project", "");
});

it("renders one Search input with the unified placeholder and submits on Enter and Search button", () => {
  const onChange = vi.fn();
  render(<JobFilters filters={{}} options={repoOptions} onChange={onChange} />);

  expect(screen.queryByLabelText("Search jobs")).toBeNull();
  const input = screen.getByLabelText("Search");
  expect(input).toHaveAttribute("placeholder", "Search ID, project, state, agent, target");

  fireEvent.change(input, { target: { value: "needle" } });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  expect(onChange).toHaveBeenCalledWith("q", "needle");

  onChange.mockClear();
  fireEvent.change(input, { target: { value: "codex-main" } });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onChange).toHaveBeenCalledWith("q", "codex-main");

  // State, Agent, and Target selects remain intact.
  expect(screen.getByRole("combobox", { name: "Filter by state" })).toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "Filter by agent" })).toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "Filter by target" })).toBeInTheDocument();
});

it("renders Show dismissed and Show removed worktrees switches reflecting filters and toggling 1/empty", () => {
  const onChange = vi.fn();
  const { rerender } = render(<JobFilters filters={{}} options={repoOptions} onChange={onChange} />);

  const dismissedSwitch = screen.getByRole("switch", { name: "Show dismissed" });
  const removedSwitch = screen.getByRole("switch", { name: "Show removed worktrees" });
  expect(dismissedSwitch).not.toBeChecked();
  expect(removedSwitch).not.toBeChecked();

  fireEvent.click(dismissedSwitch);
  expect(onChange).toHaveBeenCalledWith("show_dismissed", "1");

  fireEvent.click(removedSwitch);
  expect(onChange).toHaveBeenCalledWith("show_removed", "1");

  onChange.mockClear();
  rerender(<JobFilters filters={{ show_dismissed: "1", show_removed: "1" }} options={repoOptions} onChange={onChange} />);
  expect(screen.getByRole("switch", { name: "Show dismissed" })).toBeChecked();
  expect(screen.getByRole("switch", { name: "Show removed worktrees" })).toBeChecked();

  fireEvent.click(screen.getByRole("switch", { name: "Show dismissed" }));
  expect(onChange).toHaveBeenCalledWith("show_dismissed", "");

  fireEvent.click(screen.getByRole("switch", { name: "Show removed worktrees" }));
  expect(onChange).toHaveBeenCalledWith("show_removed", "");
});

it("shows no visible field label and keeps each accessible name", () => {
  render(<JobFilters filters={{}} options={{ states: [], projects: [], agents: [], targets: [] }} onChange={vi.fn()} />);
  for (const label of ["State", "Repository", "Agent", "Target"]) expect(screen.queryByText(label, { exact: true })).not.toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Search" })).toBeInTheDocument();
  for (const name of ["state", "repository", "agent", "target"]) expect(screen.getByRole("combobox", { name: `Filter by ${name}` })).toBeInTheDocument();
});

it("gives the unchecked switch a track and thumb with at least 3:1 contrast in both themes", () => {
  render(<JobFilters filters={{}} options={{ states: [], projects: [], agents: [], targets: [] }} onChange={vi.fn()} />);
  const track = screen.getByRole("switch", { name: "Show dismissed" });
  expect(track).toHaveClass("bg-input");
  expect(track.firstElementChild).toHaveClass("bg-card");

  const css = readFileSync(resolve(process.cwd(), "src/styles/globals.css"), "utf8");
  const [dark, light] = css.split(':root[data-theme="light"]');
  const token = (block: string, name: string) => block.match(new RegExp(`--color-${name}:\\s*(#[0-9a-f]{6})`, "i"))?.[1] as string;
  for (const block of [dark, light]) {
    for (const against of ["card", "background"]) expect(contrastRatio(token(block, "input"), token(block, against))).toBeGreaterThanOrEqual(3);
  }
});
