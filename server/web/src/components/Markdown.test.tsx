import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Markdown } from "./Markdown";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("renders GFM as formatted elements", () => {
  render(<Markdown text={"# Title\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n~~gone~~"} />);
  expect(screen.getByRole("heading", { name: "Title" })).toBeInTheDocument();
  expect(screen.getAllByRole("listitem")).toHaveLength(2);
  expect(screen.getByRole("table")).toBeInTheDocument();
});

it("renders hostile HTML as text and creates no element", () => {
  const { container } = render(<Markdown text={'<script>alert(1)</script>\n\n<img src=x onerror="alert(1)">'} />);
  expect(container.querySelector("script")).toBeNull();
  expect(container.querySelector("img")).toBeNull();
  expect(container.textContent).toContain("alert(1)");
});

it("drops javascript: link targets and hardens other links", () => {
  render(<Markdown text={"[bad](javascript:alert(1)) [good](https://example.com)"} />);
  const bad = screen.getByText("bad");
  expect(bad.getAttribute("href") ?? "").not.toContain("javascript:");
  const good = screen.getByRole("link", { name: "good" });
  expect(good).toHaveAttribute("rel", "noreferrer noopener");
  expect(good).toHaveAttribute("target", "_blank");
});

it("switches between rendered and raw text", () => {
  render(<Markdown text={"# Title"} />);
  const group = screen.getByRole("group", { name: "Markdown view" });
  expect(group).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Rendered" })).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(screen.getByRole("button", { name: "Raw" }));
  expect(screen.queryByRole("heading")).toBeNull();
  expect(screen.getByText("# Title")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Raw" })).toHaveAttribute("aria-pressed", "true");
});

it("copies a code block", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  render(<Markdown text={"```ts\nconst a = 1;\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("const a = 1;"));
  expect(await screen.findByRole("button", { name: "Copied" })).toBeInTheDocument();
});

it("fails gracefully when the clipboard is missing or rejects", async () => {
  vi.stubGlobal("navigator", {});
  const { unmount } = render(<Markdown text={"```\nx\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  expect(await screen.findByRole("button", { name: "Copy failed" })).toBeInTheDocument();
  unmount();
  vi.stubGlobal("navigator", { clipboard: { writeText: vi.fn().mockRejectedValue(new Error("denied")) } });
  render(<Markdown text={"```\nx\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  expect(await screen.findByRole("button", { name: "Copy failed" })).toBeInTheDocument();
});

it("renders text over 50,000 characters as plain text with a notice", () => {
  const big = `# Heading\n${"a".repeat(50_000)}`;
  render(<Markdown text={big} />);
  expect(screen.queryByRole("heading")).toBeNull();
  expect(screen.getByRole("status")).toHaveTextContent("50,000");
});

it("keeps rendering text of exactly 50,000 characters as markdown", () => {
  render(<Markdown text={`# H${"a".repeat(49_997)}`} />);
  expect(screen.getByRole("heading")).toBeInTheDocument();
});

it("does not re-parse unchanged text on rerender", () => {
  const { rerender, container } = render(<Markdown text="# Same" />);
  const heading = container.querySelector("h1");
  rerender(<Markdown text="# Same" />);
  expect(container.querySelector("h1")).toBe(heading);
});
