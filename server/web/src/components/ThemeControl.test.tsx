import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ThemeControl } from "./ThemeControl";
import { ViewNav } from "./ViewNav";

beforeEach(() => {
  document.documentElement.removeAttribute("data-theme");
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
});
afterEach(() => {
  vi.unstubAllGlobals();
});

it("offers Dark, Light, and System with System checked by default", () => {
  render(<ThemeControl />);
  const group = screen.getByRole("group", { name: "Theme" });
  expect(within(group).getAllByRole("radio")).toHaveLength(3);
  for (const name of ["Dark", "Light", "System"]) expect(within(group).getByRole("radio", { name })).toBeInTheDocument();
  expect(screen.getByRole("radio", { name: "System" })).toBeChecked();
});

it("applies and stores a picked theme, and shows it after a remount", () => {
  const { unmount } = render(<ThemeControl />);
  fireEvent.click(screen.getByRole("radio", { name: "Light" }));
  expect(screen.getByRole("radio", { name: "Light" })).toBeChecked();
  expect(document.documentElement).toHaveAttribute("data-theme", "light");
  expect(localStorage.getItem("refract.theme")).toBe("light");
  unmount();
  render(<ThemeControl />);
  expect(screen.getByRole("radio", { name: "Light" })).toBeChecked();
  fireEvent.click(screen.getByRole("radio", { name: "System" }));
  expect(document.documentElement).not.toHaveAttribute("data-theme");
});

it("is part of the header", () => {
  render(<ViewNav current="overview" onNavigate={vi.fn()} />);
  expect(within(screen.getByRole("banner")).getByRole("group", { name: "Theme" })).toBeInTheDocument();
});
