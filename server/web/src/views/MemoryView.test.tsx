import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it } from "vitest";
import type { MemoryEntry, MemoryScope } from "../api";
import { MemoryView } from "./MemoryView";

const entry = (id: string, title: string, extra: Partial<MemoryEntry> = {}): MemoryEntry => ({
  id,
  title,
  kind: "style",
  date: "2026-12-28",
  confidence: "stated",
  reason: "",
  pinned: false,
  ...extra,
});
const scope = (key: string, extra: Partial<MemoryScope> = {}): MemoryScope => ({
  tier: key ? "project" : "global",
  key,
  root: key ? `/work/${key}` : "",
  active: [],
  superseded: [],
  unreadable: [],
  error: null,
  ...extra,
});
const scopes = [
  scope("", {
    active: [entry("M-0001", "Use short sentences", { pinned: true, reason: "They are easier to read." }), entry("M-0002", "Likes tabs", { confidence: "inferred", date: null })],
    superseded: [entry("M-0003", "Use long sentences")],
  }),
  scope("api", { active: [entry("M-0004", "Keep SQLite", { kind: "decision" })] }),
];
/** The select picks an option only after the full sequence of pointer events. */
const choose = (option: HTMLElement) => {
  fireEvent.pointerDown(option);
  fireEvent.mouseDown(option);
  fireEvent.pointerUp(option);
  fireEvent.mouseUp(option);
  fireEvent.click(option);
};
const section = (name: string) => screen.getByRole("region", { name });

it("lists the global entries first and then each repository, with the superseded entries collapsed", () => {
  render(<MemoryView scopes={scopes} />);
  expect(screen.getByRole("heading", { level: 1, name: "Memory" })).toBeInTheDocument();
  expect(screen.getAllByRole("heading", { level: 2 }).map((heading) => heading.textContent)).toEqual(["Global", "/work/api"]);

  const [pinned, inferred] = within(section("Global")).getAllByRole("listitem");
  expect(pinned).toHaveTextContent("Use short sentencesPinnedstyle · stated · 2026-12-28 · M-0001They are easier to read.");
  expect(inferred).toHaveTextContent("Likes tabsNot shown to sessionsstyle · inferred · M-0002");
  expect(section("Global")).toHaveTextContent("2 active");

  expect(screen.queryByText("Use long sentences")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Superseded (1)" }));
  expect(screen.getByRole("list", { name: "Superseded entries of Global" })).toHaveTextContent("Use long sentences");
});

it("finds the entries that hold every word, in any letter case, and says when none does", () => {
  render(<MemoryView scopes={scopes} />);
  const search = screen.getByRole("textbox", { name: "Search memory" });
  fireEvent.change(search, { target: { value: "EASIER short" } });
  expect(screen.getAllByRole("listitem")).toHaveLength(1);
  expect(screen.queryByRole("region", { name: "/work/api" })).not.toBeInTheDocument();
  fireEvent.change(search, { target: { value: "short sqlite" } });
  expect(screen.getByRole("status")).toHaveTextContent("No entry matches the filters.");
});

it("filters by kind and by scope", async () => {
  render(<MemoryView scopes={scopes} />);
  fireEvent.click(screen.getByRole("combobox", { name: "Filter by kind" }));
  choose(await screen.findByRole("option", { name: "decision" }));
  expect(screen.getAllByRole("region").map((region) => region.getAttribute("aria-labelledby"))).toEqual(["memory-project:api"]);
  fireEvent.click(screen.getByRole("combobox", { name: "Filter by scope" }));
  choose(await screen.findByRole("option", { name: "Global" }));
  expect(screen.getByRole("status")).toHaveTextContent("No entry matches the filters.");
});

it("names the sections that the server cannot read and the error of a scope", () => {
  render(<MemoryView scopes={[scope("", { unreadable: ["Bad kind"] }), scope("api", { error: "cannot read memory.md" })]} />);
  expect(section("Global")).toHaveTextContent("Bad kind");
  expect(within(section("/work/api")).getByRole("alert")).toHaveTextContent("cannot read memory.md");
});

it("shows loading, an error, and the empty message", () => {
  const { rerender } = render(<MemoryView scopes={null} loading />);
  expect(screen.getByText("Loading memory")).toBeInTheDocument();
  rerender(<MemoryView scopes={null} error="Memory failed" />);
  expect(screen.getByRole("alert")).toHaveTextContent("Memory failed");
  rerender(<MemoryView scopes={[scope("")]} />);
  expect(screen.getByText(/^No memory yet/)).toBeInTheDocument();
  expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
});
