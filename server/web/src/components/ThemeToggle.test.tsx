import { readFileSync } from "node:fs";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "../App";
import { THEME_STORAGE_KEY, ThemeProvider } from "../lib/theme";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { CommandPalette } from "./CommandPalette";
import { ThemeToggle } from "./ThemeToggle";

const INDEX_HTML = readFileSync("index.html", "utf8");

function extractInlineScript(html: string): string | null {
  const headMatch = /<head>([\s\S]*?)<\/head>/i.exec(html);
  if (!headMatch) return null;
  const scriptMatch = /<script(?:\s+[^>]*)?>([\s\S]*?)<\/script>/i.exec(headMatch[1]);
  return scriptMatch ? scriptMatch[1].trim() : null;
}

beforeEach(() => {
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
});

it("defaults to System when no theme is stored", () => {
  render(<ThemeToggle />);
  const group = screen.getByRole("group", { name: "Theme" });
  expect(within(group).getByRole("button", { name: "System" })).toHaveAttribute("aria-pressed", "true");
  expect(within(group).getByRole("button", { name: "Light" })).toHaveAttribute("aria-pressed", "false");
  expect(within(group).getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "false");
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
});

it("restores a stored theme on mount and applies data-theme", () => {
  localStorage.setItem(THEME_STORAGE_KEY, "dark");
  render(<ThemeToggle />);
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
});

it("stores light and dark choices, clears storage on System, and updates data-theme", () => {
  render(<ThemeToggle />);

  fireEvent.click(screen.getByRole("button", { name: "Dark" }));
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("dark");
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");

  fireEvent.click(screen.getByRole("button", { name: "Light" }));
  expect(screen.getByRole("button", { name: "Light" })).toHaveAttribute("aria-pressed", "true");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("light");
  expect(document.documentElement.getAttribute("data-theme")).toBe("light");

  fireEvent.click(screen.getByRole("button", { name: "System" }));
  expect(screen.getByRole("button", { name: "System" })).toHaveAttribute("aria-pressed", "true");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
});

it("keeps working when localStorage throws", () => {
  const broken = {
    getItem() {
      throw new DOMException("Access denied", "SecurityError");
    },
    setItem() {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    },
    removeItem() {
      throw new DOMException("Access denied", "SecurityError");
    },
  };
  render(<ThemeToggle storage={broken} />);
  expect(screen.getByRole("button", { name: "System" })).toHaveAttribute("aria-pressed", "true");

  fireEvent.click(screen.getByRole("button", { name: "Dark" }));
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
});

it("includes an inline head script in index.html that applies refract-theme before paint and handles storage errors", () => {
  const script = extractInlineScript(INDEX_HTML);
  expect(script).not.toBeNull();

  const runScript = new Function(script ?? "");

  localStorage.setItem(THEME_STORAGE_KEY, "dark");
  runScript();
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");

  document.documentElement.removeAttribute("data-theme");
  localStorage.setItem(THEME_STORAGE_KEY, "light");
  runScript();
  expect(document.documentElement.getAttribute("data-theme")).toBe("light");

  document.documentElement.removeAttribute("data-theme");
  localStorage.setItem(THEME_STORAGE_KEY, "unknown");
  runScript();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);

  document.documentElement.removeAttribute("data-theme");
  localStorage.removeItem(THEME_STORAGE_KEY);
  runScript();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);

  vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
    throw new DOMException("Access denied", "SecurityError");
  });
  expect(() => runScript()).not.toThrow();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
});

it("updates when another tab changes refract-theme via storage event", () => {
  render(<ThemeToggle />);
  expect(screen.getByRole("button", { name: "System" })).toHaveAttribute("aria-pressed", "true");

  localStorage.setItem(THEME_STORAGE_KEY, "dark");
  act(() => {
    window.dispatchEvent(new StorageEvent("storage", { key: THEME_STORAGE_KEY, newValue: "dark" }));
  });
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
});

it("renders the theme toggle in the dashboard shell header across views", () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(() => new Promise(() => {})),
  );
  history.replaceState({}, "", "/dashboard/");
  const { unmount } = render(<App />, { wrapper: createQueryWrapper(createTestQueryClient()) });
  const header = screen.getByRole("banner");
  expect(within(header).getByRole("group", { name: "Theme" })).toBeInTheDocument();
  expect(within(header).getByRole("button", { name: "Light" })).toBeInTheDocument();
  expect(within(header).getByRole("button", { name: "Dark" })).toBeInTheDocument();
  expect(within(header).getByRole("button", { name: "System" })).toBeInTheDocument();

  unmount();
  history.replaceState({}, "", "/dashboard/board");
  render(<App />, { wrapper: createQueryWrapper(createTestQueryClient()) });
  const boardHeader = screen.getByRole("banner");
  expect(within(boardHeader).getByRole("group", { name: "Theme" })).toBeInTheDocument();
});

it("keeps ThemeToggle and CommandPalette in sync through ThemeProvider even when localStorage throws", () => {
  const broken = {
    getItem() {
      throw new DOMException("Access denied", "SecurityError");
    },
    setItem() {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    },
    removeItem() {
      throw new DOMException("Access denied", "SecurityError");
    },
  };
  const dispatchSpy = vi.spyOn(window, "dispatchEvent");
  const queryClient = createTestQueryClient();
  const loadCards = vi.fn().mockResolvedValue({ cards: [], truncated: false, options: { projects: [] } });
  const { rerender } = render(
    <ThemeProvider storage={broken}>
      <ThemeToggle />
      <CommandPalette open={false} onOpenChange={vi.fn()} onNavigate={vi.fn()} loadCards={loadCards} />
    </ThemeProvider>,
    { wrapper: createQueryWrapper(queryClient) },
  );

  expect(screen.getByRole("button", { name: "System" })).toHaveAttribute("aria-pressed", "true");

  rerender(
    <ThemeProvider storage={broken}>
      <ThemeToggle />
      <CommandPalette open onOpenChange={vi.fn()} onNavigate={vi.fn()} loadCards={loadCards} />
    </ThemeProvider>,
  );
  fireEvent.click(screen.getByRole("option", { name: /Set theme to Dark/i }));

  rerender(
    <ThemeProvider storage={broken}>
      <ThemeToggle />
      <CommandPalette open={false} onOpenChange={vi.fn()} onNavigate={vi.fn()} loadCards={loadCards} />
    </ThemeProvider>,
  );
  expect(screen.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
  expect(dispatchSpy).not.toHaveBeenCalled();
});
