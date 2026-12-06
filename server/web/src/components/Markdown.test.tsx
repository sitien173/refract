import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import ReactMarkdown from "react-markdown";
import { afterEach, expect, it, vi } from "vitest";
import { Markdown } from "./Markdown";

vi.mock("react-markdown", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react-markdown")>();
  return { ...actual, default: vi.fn(actual.default) };
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.mocked(ReactMarkdown).mockClear();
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
  expect(screen.getByText("bad")).toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "bad" })).toBeNull();
  expect(screen.getByText("bad").closest("a")).toBeNull();
  expect(screen.getAllByRole("link")).toHaveLength(1);
  const good = screen.getByRole("link", { name: "good" });
  expect(good).toHaveAttribute("rel", "noreferrer noopener");
  expect(good).toHaveAttribute("target", "_blank");
});

it("always renders markdown and shows no Rendered or Raw toggle", () => {
  render(<Markdown text={"# Title"} />);
  expect(screen.getByRole("heading", { name: "Title" })).toBeInTheDocument();
  expect(screen.queryByRole("group", { name: "Markdown view" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Rendered" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Raw" })).toBeNull();
});

it("copies a code block", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  render(<Markdown text={"```ts\nconst a = 1;\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("const a = 1;"));
  expect(await screen.findByRole("status")).toHaveTextContent("Copied");
});

it("fails gracefully when the clipboard is missing or rejects", async () => {
  vi.stubGlobal("navigator", {});
  const { unmount } = render(<Markdown text={"```\nx\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  expect(await screen.findByRole("status")).toHaveTextContent("Copy failed");
  unmount();
  vi.stubGlobal("navigator", { clipboard: { writeText: vi.fn().mockRejectedValue(new Error("denied")) } });
  render(<Markdown text={"```\nx\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  expect(await screen.findByRole("status")).toHaveTextContent("Copy failed");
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
  const { rerender } = render(<Markdown text="# Same" />);
  rerender(<Markdown text="# Same" />);
  expect(ReactMarkdown).toHaveBeenCalledTimes(1);
  rerender(<Markdown text="# Other" />);
  expect(ReactMarkdown).toHaveBeenCalledTimes(2);
});

it("never creates an img element and shows the alt text instead", () => {
  const { container } = render(<Markdown text={"![diagram](https://evil.test/?q=1) ![](https://evil.test/b.png)"} />);
  expect(container.querySelector("img")).toBeNull();
  expect(container.textContent).toContain("diagram");
  expect(container.textContent).toContain("[image]");
});

it("renders oversized plain-text fallback at 13 px without text-xs", () => {
  const big = `# Heading\n${"a".repeat(50_000)}`;
  const { container } = render(<Markdown text={big} />);
  const pre = container.querySelector("pre");
  expect(pre).not.toBeNull();
  expect(pre).toHaveClass("text-[0.8125rem]");
  expect(pre).not.toHaveClass("text-xs");
});
