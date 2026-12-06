import { fireEvent, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { applyTheme, readTheme, THEME_STORAGE_KEY, ThemeProvider, useTheme, writeTheme } from "./theme";

beforeEach(() => {
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
});

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.clear();
  document.documentElement.removeAttribute("data-theme");
});

it("reads system when no theme is stored", () => {
  expect(readTheme()).toBe("system");
});

it("reads stored light and dark themes", () => {
  localStorage.setItem(THEME_STORAGE_KEY, "light");
  expect(readTheme()).toBe("light");

  localStorage.setItem(THEME_STORAGE_KEY, "dark");
  expect(readTheme()).toBe("dark");
});

it("reads unknown stored values as system", () => {
  for (const invalid of ["", "system", "sepia", "DARK", "Light"]) {
    localStorage.setItem(THEME_STORAGE_KEY, invalid);
    expect(readTheme()).toBe("system");
  }
});

it("reads system when storage.getItem throws or localStorage is unavailable", () => {
  const broken = {
    getItem() {
      throw new DOMException("Access denied", "SecurityError");
    },
  };
  expect(readTheme(broken)).toBe("system");
  expect(readTheme(null)).toBe("system");

  vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
    throw new DOMException("Access denied", "SecurityError");
  });
  expect(readTheme()).toBe("system");
});

it("writes light and dark to storage and removes the key for system", () => {
  writeTheme("dark");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("dark");

  writeTheme("light");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("light");

  writeTheme("system");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
});

it("ignores storage errors when writing a theme", () => {
  const broken = {
    setItem() {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    },
    removeItem() {
      throw new DOMException("Access denied", "SecurityError");
    },
  };
  expect(() => writeTheme("dark", broken)).not.toThrow();
  expect(() => writeTheme("system", broken)).not.toThrow();
  expect(() => writeTheme("light", null)).not.toThrow();

  vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
    throw new DOMException("Access denied", "SecurityError");
  });
  expect(() => writeTheme("dark")).not.toThrow();
  expect(() => writeTheme("system")).not.toThrow();
});

it("applies light and dark as data-theme and removes the attribute for system", () => {
  applyTheme("dark");
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");

  applyTheme("light");
  expect(document.documentElement.getAttribute("data-theme")).toBe("light");

  applyTheme("system");
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
});

it("applies to an explicit root element and ignores null root", () => {
  const root = document.createElement("html");
  applyTheme("dark", root);
  expect(root.getAttribute("data-theme")).toBe("dark");

  applyTheme("system", root);
  expect(root.hasAttribute("data-theme")).toBe(false);

  expect(() => applyTheme("dark", null)).not.toThrow();
});

function ThemeConsumer({ id }: { id: string }) {
  const { theme, setTheme } = useTheme();
  return createElement(
    "div",
    null,
    createElement("span", { "data-consumer": id }, `${id}:${theme}`),
    createElement("button", { type: "button", onClick: () => setTheme("dark") }, `Dark-${id}`),
    createElement("button", { type: "button", onClick: () => setTheme("light") }, `Light-${id}`),
  );
}

it("shares theme state across ThemeProvider consumers even when storage throws, without synthetic storage events", () => {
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

  render(createElement(ThemeProvider, { storage: broken }, createElement(ThemeConsumer, { id: "a" }), createElement(ThemeConsumer, { id: "b" })));

  expect(screen.getByText("a:system")).toBeInTheDocument();
  expect(screen.getByText("b:system")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Dark-a" }));
  expect(screen.getByText("a:dark")).toBeInTheDocument();
  expect(screen.getByText("b:dark")).toBeInTheDocument();
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
  expect(dispatchSpy).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole("button", { name: "Light-b" }));
  expect(screen.getByText("a:light")).toBeInTheDocument();
  expect(screen.getByText("b:light")).toBeInTheDocument();
  expect(document.documentElement.getAttribute("data-theme")).toBe("light");
  expect(dispatchSpy).not.toHaveBeenCalled();
});
