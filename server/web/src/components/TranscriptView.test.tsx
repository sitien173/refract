import { act, fireEvent, render, screen, within } from "@testing-library/react";
import ReactMarkdown from "react-markdown";
import { expect, it, vi } from "vitest";
import { reduceTranscript, type TranscriptRow } from "../transcript/reduce";
import { scrollingElement, TranscriptView } from "./TranscriptView";

vi.mock("react-markdown", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react-markdown")>();
  return { ...actual, default: vi.fn(actual.default) };
});

const row = (over: Partial<TranscriptRow> & Pick<TranscriptRow, "id" | "kind">): TranscriptRow => ({ attempt: 1, text: "", ...over });
const trigger = (name: RegExp | string) => screen.getByRole("button", { name });

it("accepts readonly TranscriptRow[] for rows prop without cast", () => {
  const readonlyRows: readonly TranscriptRow[] = [row({ id: "assistant-0", kind: "assistant", text: "hello rows", state: "completed" })];
  render(<TranscriptView rows={readonlyRows} />);
  expect(screen.getByText("hello rows")).toBeInTheDocument();
});

it("renders hostile assistant text literally, streaming or complete", () => {
  const hostile = "<img src=x onerror=alert(1)> <script>alert(2)</script>";
  const { container } = render(
    <TranscriptView rows={[row({ id: "assistant-0", kind: "assistant", text: hostile, state: "completed" }), row({ id: "assistant-1", kind: "assistant", text: hostile })]} />,
  );
  expect(container.querySelector("img")).toBeNull();
  expect(container.querySelector("script")).toBeNull();
  expect(container.textContent).toContain("onerror=alert(1)");
});

it("renders streaming assistant text as plain text and completed text as markdown", () => {
  const streaming = row({ id: "assistant-0", kind: "assistant", text: "**bold**" });
  const { rerender, container } = render(<TranscriptView rows={[streaming]} />);
  expect(container.querySelector("strong")).toBeNull();
  expect(screen.getByText("**bold**")).toBeInTheDocument();
  rerender(<TranscriptView rows={[{ ...streaming, state: "completed" }]} />);
  expect(container.querySelector("strong")).toHaveTextContent("bold");
});

it("renders an unfinished assistant row as markdown once something follows it or the job is terminal", () => {
  const first = row({ id: "assistant-0", kind: "assistant", text: "**one**" });
  const { rerender, container } = render(<TranscriptView rows={[first, row({ id: "tool-1", kind: "tool", text: "Bash", state: "running" })]} />);
  expect(container.querySelector("strong")).toHaveTextContent("one");
  rerender(<TranscriptView rows={[first]} terminal />);
  expect(container.querySelector("strong")).toHaveTextContent("one");
});

const mixed = (): TranscriptRow[] => [
  row({ id: "thinking-0", kind: "thinking", text: "pondering deeply" }),
  row({ id: "assistant-1", kind: "assistant", text: "visible answer", state: "completed" }),
  row({ id: "tool-2", kind: "tool", text: "Read", state: "completed", input: { file_path: "/a/b.ts" }, output: "file body" }),
  row({ id: "tool-3", kind: "tool", text: "Bash", state: "running", input: { command: "ls" } }),
  row({ id: "tool-4", kind: "tool", text: "Grep", state: "failed", input: { pattern: "x" }, output: "boom" }),
  row({ id: "tool-5", kind: "tool", text: "Write", state: "interrupted", input: { file_path: "/w.ts" } }),
  row({ id: "notice-6", kind: "notice", text: "rate limited", data: { level: "error" } }),
  row({ id: "notice-7", kind: "notice", text: "resumed quietly", data: { level: "info" } }),
  row({ id: "file-8", kind: "file", text: "src/changed.ts" }),
];

it("applies the default expansion rules", () => {
  render(<TranscriptView rows={mixed()} />);
  const expanded = (name: RegExp) => trigger(name).getAttribute("aria-expanded");
  expect(expanded(/^Assistant/)).toBe("true");
  expect(expanded(/^Thinking/)).toBe("false");
  expect(expanded(/^Read/)).toBe("false");
  expect(expanded(/^Bash/)).toBe("true");
  expect(expanded(/^Grep/)).toBe("true");
  expect(expanded(/^Write/)).toBe("true");
  expect(expanded(/rate limited/)).toBe("true");
  expect(expanded(/resumed quietly/)).toBe("false");
  expect(screen.getByText("visible answer")).toBeInTheDocument();
  expect(screen.queryByText("pondering deeply")).toBeNull();
  expect(screen.getByText("src/changed.ts")).toBeInTheDocument();
});

it("shows icons per kind without exposing them to assistive technology", () => {
  const { container } = render(<TranscriptView rows={mixed()} />);
  for (const item of container.querySelectorAll("li")) expect(item.querySelector("svg[aria-hidden='true']")).not.toBeNull();
});

it("keeps user toggles across appends and later default changes", () => {
  const base = mixed();
  const { rerender } = render(<TranscriptView rows={base} />);
  fireEvent.click(trigger(/^Bash/));
  expect(trigger(/^Bash/)).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(trigger(/^Read/));
  expect(trigger(/^Read/)).toHaveAttribute("aria-expanded", "true");
  const next = base.map((r) => (r.id === "tool-3" ? { ...r, state: "failed", output: "late" } : r));
  rerender(<TranscriptView rows={[...next, row({ id: "assistant-9", kind: "assistant", text: "more" })]} />);
  expect(trigger(/^Bash/)).toHaveAttribute("aria-expanded", "false");
  expect(trigger(/^Read/)).toHaveAttribute("aria-expanded", "true");
});

it("collapses a running tool by default once it completes", () => {
  const running = row({ id: "tool-0", kind: "tool", text: "Bash", state: "running", input: { command: "ls" } });
  const { rerender } = render(<TranscriptView rows={[running]} />);
  expect(trigger(/^Bash/)).toHaveAttribute("aria-expanded", "true");
  rerender(<TranscriptView rows={[{ ...running, state: "completed", output: "ok" }]} />);
  expect(trigger(/^Bash/)).toHaveAttribute("aria-expanded", "false");
});

it("labels collapsed tools briefly and shows full input, output, duration, and the truncation marker when expanded", () => {
  const command = `echo ${"x".repeat(300)}\nsecond line`;
  const tool = row({ id: "tool-0", kind: "tool", text: "Bash", state: "completed", input: { command }, output: "line one\nline two", truncated: true, durationMs: 1234 });
  render(<TranscriptView rows={[tool]} />);
  const label = trigger(/^Bash/);
  expect(label.textContent).toContain("echo xxx");
  expect(label.textContent).not.toContain("second line");
  expect(label.textContent?.length ?? 0).toBeLessThan(200);
  expect(label).toHaveTextContent("1.2s");
  expect(screen.queryByText("truncated at 20k")).toBeNull();
  fireEvent.click(label);
  expect(screen.getByText(/second line/)).toBeInTheDocument();
  expect(screen.getByText(/line two/)).toBeInTheDocument();
  expect(screen.getByText("truncated at 20k")).toBeInTheDocument();
});

it("labels path-based tools with the path", () => {
  render(<TranscriptView rows={[row({ id: "tool-0", kind: "tool", text: "Read", state: "completed", input: { file_path: "/repo/src/a.ts" } })]} />);
  expect(trigger(/^Read/)).toHaveTextContent("/repo/src/a.ts");
});

it("shows every row under the All filter by default with counts per filter, and keeps Expand all and Collapse all", () => {
  render(<TranscriptView rows={mixed()} />);
  const filters = screen.getByRole("group", { name: "Transcript filter" });
  expect(
    within(filters)
      .getAllByRole("button")
      .map((b) => b.textContent),
  ).toEqual(["All (9)", "Messages (2)", "Tools (4)", "Errors (2)", "Changes (2)"]);
  expect(within(filters).getByRole("button", { name: "All (9)" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "Expand all" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Collapse all" })).toBeInTheDocument();
  expect(screen.getByText("visible answer")).toBeInTheDocument();
  expect(screen.getByText("src/changed.ts")).toBeInTheDocument();
  expect(trigger(/^Read/)).toBeInTheDocument();
});

it("filters rows to messages, tools, errors, or changes and back to all", () => {
  render(<TranscriptView rows={mixed()} />);
  const pick = (name: RegExp) => fireEvent.click(within(screen.getByRole("group", { name: "Transcript filter" })).getByRole("button", { name }));

  pick(/^Messages/);
  expect(screen.getByRole("button", { name: /^Messages/ })).toHaveAttribute("aria-pressed", "true");
  expect(trigger(/^Assistant/)).toBeInTheDocument();
  expect(trigger(/^Thinking/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Read/ })).toBeNull();
  expect(screen.queryByText("src/changed.ts")).toBeNull();

  pick(/^Tools/);
  for (const name of [/^Read/, /^Bash/, /^Grep/, /^Write/]) expect(trigger(name)).toBeInTheDocument();
  expect(screen.queryByText("visible answer")).toBeNull();

  pick(/^Errors/);
  expect(trigger(/^Grep/)).toBeInTheDocument();
  expect(trigger(/rate limited/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Read/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /resumed quietly/ })).toBeNull();

  pick(/^Changes/);
  expect(trigger(/^Write/)).toBeInTheDocument();
  expect(screen.getByText("src/changed.ts")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Bash/ })).toBeNull();

  pick(/^All/);
  expect(screen.getByText("visible answer")).toBeInTheDocument();
  expect(trigger(/^Read/)).toBeInTheDocument();
});

it("says so when no row matches the filter", () => {
  render(<TranscriptView rows={[row({ id: "assistant-0", kind: "assistant", text: "only text", state: "completed" })]} />);
  fireEvent.click(screen.getByRole("button", { name: "Errors (0)" }));
  expect(screen.getByText("No events match this filter.")).toBeInTheDocument();
});

it("groups consecutive tool calls of one turn and keeps a lone tool call as its own row", () => {
  const rows = [
    row({ id: "assistant-0", kind: "assistant", text: "first", state: "completed" }),
    row({ id: "tool-1", kind: "tool", text: "Read", state: "completed", input: { file_path: "/a.ts" } }),
    row({ id: "tool-2", kind: "tool", text: "Grep", state: "completed", input: { pattern: "x" } }),
    row({ id: "tool-3", kind: "tool", text: "Read", state: "completed", input: { file_path: "/b.ts" } }),
    row({ id: "assistant-4", kind: "assistant", text: "second", state: "completed" }),
    row({ id: "tool-5", kind: "tool", text: "Bash", state: "completed", input: { command: "ls" } }),
  ];
  render(<TranscriptView rows={rows} />);
  const group = trigger(/^3 tool calls/);
  expect(group).toHaveTextContent("Read, Grep");
  // Every tool in it completed, so the group starts collapsed.
  expect(group).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("button", { name: /^Grep/ })).toBeNull();
  expect(trigger(/^Bash/)).toBeInTheDocument();
  fireEvent.click(group);
  expect(screen.getByRole("list", { name: "3 tool calls" })).toBeInTheDocument();
  expect(trigger(/^Grep/)).toHaveAttribute("aria-expanded", "false");
});

it("opens a tool group by default while one of its tools runs or failed, and summarizes those states", () => {
  render(<TranscriptView rows={mixed()} />);
  const group = trigger(/^4 tool calls/);
  expect(group).toHaveAttribute("aria-expanded", "true");
  expect(group).toHaveTextContent("1 running · 1 failed · 1 interrupted");
});

it("does not group tool calls of different attempts", () => {
  const rows = [row({ id: "tool-0", kind: "tool", text: "Read", state: "completed" }), row({ id: "tool-1", kind: "tool", text: "Bash", state: "completed", attempt: 2 })];
  render(<TranscriptView rows={rows} />);
  expect(screen.queryByRole("button", { name: /tool calls/ })).toBeNull();
  expect(trigger(/^Read/)).toBeInTheDocument();
  expect(trigger(/^Bash/)).toBeInTheDocument();
});

it("expands and collapses every row and tool group", () => {
  render(<TranscriptView rows={mixed()} />);
  fireEvent.click(screen.getByRole("button", { name: "Expand all" }));
  for (const name of [/^Assistant/, /^Thinking/, /^4 tool calls/, /^Read/, /^Bash/, /^Grep/, /^Write/, /rate limited/, /resumed quietly/])
    expect(trigger(name)).toHaveAttribute("aria-expanded", "true");
  fireEvent.click(screen.getByRole("button", { name: "Collapse all" }));
  for (const name of [/^Assistant/, /^Thinking/, /^4 tool calls/, /rate limited/, /resumed quietly/]) expect(trigger(name)).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("button", { name: /^Read/ })).toBeNull();
  fireEvent.click(trigger(/^4 tool calls/));
  for (const name of [/^Read/, /^Bash/, /^Grep/, /^Write/]) expect(trigger(name)).toHaveAttribute("aria-expanded", "false");
});

it("renders every row with no window and keeps revealed rows when one is appended", () => {
  const events = Array.from({ length: 120 }, (_, i) => ({ kind: "unknown", data: { text: `row ${i}` } }));
  const rows = reduceTranscript(events);
  const { container, rerender } = render(<TranscriptView rows={rows} />);
  expect(screen.queryByText("Show earlier events")).toBeNull();
  expect(container.querySelectorAll("li")).toHaveLength(120);
  expect(container.querySelector("li")).toHaveTextContent("row 0");
  rerender(<TranscriptView rows={[...rows, row({ id: "event-120", kind: "unknown", text: "row 120" })]} />);
  expect(container.querySelectorAll("li")).toHaveLength(121);
  expect(container.querySelector("li")).toHaveTextContent("row 0");
});

it("lets the browser skip rendering of off-screen rows", () => {
  const { container } = render(<TranscriptView rows={[row({ id: "event-0", kind: "unknown", text: "x" })]} />);
  expect(container.querySelector("li")).toHaveClass("transcript-row");
});

it("keeps a tool pair as one row", () => {
  const rows = reduceTranscript([
    { kind: "tool.started", entity_id: "t1", data: { tool: "early shell" } },
    { kind: "tool.completed", entity_id: "t1", data: { status: "completed", output: "late output" } },
  ]);
  const { container } = render(<TranscriptView rows={rows} />);
  expect(container.querySelectorAll("li")).toHaveLength(1);
  fireEvent.click(trigger(/^early shell/));
  expect(screen.getByText(/late output/)).toBeInTheDocument();
});

it("re-renders only new or changed rows when one event is appended", () => {
  const renders: Record<string, number> = {};
  const counted = (r: TranscriptRow): TranscriptRow => {
    const text = r.text;
    return Object.defineProperty({ ...r }, "text", {
      enumerable: true,
      get() {
        renders[r.id] = (renders[r.id] ?? 0) + 1;
        return text;
      },
    });
  };
  const base = Array.from({ length: 5 }, (_, i) => counted({ id: `assistant-${i}`, attempt: 1, kind: "assistant", text: `row ${i}`, state: "completed" }));
  const { rerender } = render(<TranscriptView rows={base} />);
  expect(Object.values(renders).every((n) => n >= 1)).toBe(true);
  const changed = counted({ id: "assistant-4", attempt: 1, kind: "assistant", text: "row 4 changed", state: "completed" });
  const added = counted({ id: "assistant-5", attempt: 1, kind: "assistant", text: "row 5", state: "completed" });
  for (const k of Object.keys(renders)) renders[k] = 0;
  rerender(<TranscriptView rows={[...base.slice(0, 4), changed, added]} />);
  expect(renders["assistant-0"]).toBe(0);
  expect(renders["assistant-1"]).toBe(0);
  expect(renders["assistant-2"]).toBe(0);
  expect(renders["assistant-3"]).toBe(0);
  expect(renders["assistant-4"]).toBeGreaterThan(0);
  expect(renders["assistant-5"]).toBeGreaterThan(0);
});

type Scroller = { set: (top: number) => void; grow: (height: number) => void; top: () => number };

/** jsdom has no layout, so the scroller and the transcript report hand-set geometry: content is `height` tall, viewport 400. */
function scroller(container: HTMLElement): Scroller {
  const el = container.querySelector<HTMLElement>("[data-scroller]");
  const section = container.querySelector<HTMLElement>("section");
  if (!el || !section) throw new Error("missing scroller");
  let top = 0;
  let height = 1000;
  Object.defineProperty(el, "clientHeight", { configurable: true, get: () => 400 });
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => height });
  Object.defineProperty(el, "scrollTop", { configurable: true, get: () => top, set: (v: number) => (top = v) });
  el.getBoundingClientRect = () => ({ top: 0, bottom: 400, left: 0, right: 0, width: 0, height: 400, x: 0, y: 0, toJSON: () => ({}) });
  section.getBoundingClientRect = () => ({ top: 0, bottom: height - top, left: 0, right: 0, width: 0, height, x: 0, y: 0, toJSON: () => ({}) });
  return {
    set(next) {
      top = next;
      fireEvent.scroll(el);
    },
    grow(next) {
      height = next;
    },
    top: () => top,
  };
}

const many = (n: number) => Array.from({ length: n }, (_, i) => row({ id: `assistant-${i}`, kind: "assistant", text: `m${i}`, state: "completed" }));

function Host({ rows, terminal = false, finished = false }: { rows: readonly TranscriptRow[]; terminal?: boolean; finished?: boolean }) {
  return (
    <div data-scroller style={{ overflowY: "auto", height: 400 }}>
      <TranscriptView rows={rows} terminal={terminal} finished={finished} />
    </div>
  );
}

/** Lets the follow loop finish its settle frames. */
const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  });

it("follows the tail while at the bottom", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(600);
  s.grow(1200);
  rerender(<Host rows={many(4)} />);
  await settle();
  expect(s.top()).toBe(800);
  s.set(780);
  s.grow(1400);
  rerender(<Host rows={many(5)} />);
  await settle();
  expect(s.top()).toBe(1000);
  expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
});

it("does not move the viewport when scrolled up and shows a Jump to latest pill on append", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(100);
  expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  rerender(<Host rows={many(4)} />);
  await settle();
  expect(s.top()).toBe(100);
  expect(screen.getByRole("button", { name: "Jump to latest" })).toBeInTheDocument();
});

it("jumps to the end and resumes following when the pill is clicked", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(100);
  rerender(<Host rows={many(4)} />);
  fireEvent.click(screen.getByRole("button", { name: "Jump to latest" }));
  await settle();
  expect(s.top()).toBe(600);
  expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  s.grow(1200);
  rerender(<Host rows={many(5)} />);
  await settle();
  expect(s.top()).toBe(800);
});

it("hides the pill and resumes following when the user scrolls back to the bottom", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(100);
  rerender(<Host rows={many(4)} />);
  s.set(590);
  expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  s.grow(1200);
  rerender(<Host rows={many(5)} />);
  await settle();
  expect(s.top()).toBe(800);
});

it("keeps following while off-screen rows settle to a taller height after a scroll", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(600);
  s.grow(1200);
  rerender(<Host rows={many(4)} />);
  s.grow(1600);
  s.set(800);
  await settle();
  expect(s.top()).toBe(1200);
  s.grow(1800);
  rerender(<Host rows={many(5)} />);
  await settle();
  expect(s.top()).toBe(1400);
});

it("opens a finished transcript at the top without the pill, whether it arrives in one page or several", async () => {
  const { container, rerender } = render(<Host rows={[]} finished />);
  const s = scroller(container);
  rerender(<Host rows={many(40)} finished />);
  await settle();
  expect(s.top()).toBe(0);
  s.grow(2000);
  rerender(<Host rows={many(80)} finished />);
  await settle();
  expect(s.top()).toBe(0);
  expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
});

it("follows the end of a running job even when its last page has arrived", async () => {
  const { container, rerender } = render(<Host rows={[]} terminal={false} />);
  const s = scroller(container);
  rerender(<Host rows={many(40)} />);
  await settle();
  expect(s.top()).toBeGreaterThan(0);
});

it("ignores scrolling while the transcript is hidden and keeps the reader's state", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(600);
  const section = container.querySelector("section");
  if (!section) throw new Error("missing section");
  const visibleRect = section.getBoundingClientRect;
  section.getBoundingClientRect = () => ({ top: 0, bottom: 5000, left: 0, right: 0, width: 0, height: 0, x: 0, y: 0, toJSON: () => ({}) });
  s.set(0);
  rerender(<Host rows={many(4)} />);
  await settle();
  expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  section.getBoundingClientRect = visibleRect;
  s.grow(1200);
  rerender(<Host rows={many(5)} />);
  await settle();
  expect(s.top()).toBe(800);
});

it("announces the pill, places it before the rows, and activates it from the keyboard", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(100);
  rerender(<Host rows={many(4)} />);
  expect(screen.getByRole("status")).toHaveTextContent("New events below");
  const pill = screen.getByRole("button", { name: "Jump to latest" });
  const list = screen.getByRole("list");
  expect(pill.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(pill.tagName).toBe("BUTTON");
  expect(pill).not.toHaveAttribute("tabindex", "-1");
  fireEvent.click(pill);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

it("does not parse streaming assistant text and does not re-parse completed rows when an unrelated row is appended", () => {
  const spy = vi.mocked(ReactMarkdown);
  spy.mockClear();
  const streaming = row({ id: "assistant-0", kind: "assistant", text: "**live**" });
  const { rerender } = render(<TranscriptView rows={[streaming]} />);
  expect(spy).not.toHaveBeenCalled();
  rerender(<TranscriptView rows={[{ ...streaming, state: "completed" }]} />);
  expect(spy).toHaveBeenCalledTimes(1);
  rerender(<TranscriptView rows={[{ ...streaming, state: "completed" }, row({ id: "file-1", kind: "file", text: "a.ts" })]} />);
  expect(spy).toHaveBeenCalledTimes(1);
});

it("ignores scrolling of unrelated elements", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(600);
  const other = document.createElement("div");
  document.body.append(other);
  fireEvent.scroll(other);
  rerender(<Host rows={many(4)} />);
  await settle();
  expect(s.top()).toBe(600);
  other.remove();
});

it("resolves the transcript tab scroll container over the document scrolling element", () => {
  const detailPanel = document.createElement("div");
  detailPanel.style.overflow = "hidden";
  const tabsRoot = document.createElement("div");
  tabsRoot.style.position = "relative";
  const tabPanel = document.createElement("div");
  tabPanel.style.overflowY = "auto";
  const section = document.createElement("section");
  tabPanel.append(section);
  tabsRoot.append(tabPanel);
  detailPanel.append(tabsRoot);
  document.body.append(detailPanel);

  try {
    // Even before content overflows, the fixed-frame tab panel is preferred over document.scrollingElement.
    Object.defineProperty(tabPanel, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(tabPanel, "scrollHeight", { configurable: true, value: 200 });
    expect(scrollingElement(section)).toBe(tabPanel);

    // When content overflows, the tab panel is returned directly.
    Object.defineProperty(tabPanel, "scrollHeight", { configurable: true, value: 1200 });
    expect(scrollingElement(section)).toBe(tabPanel);

    // If an inner scroll container does not overflow but an outer scroll container does, prefer the overflowing one.
    Object.defineProperty(tabPanel, "scrollHeight", { configurable: true, value: 200 });
    detailPanel.style.overflowY = "auto";
    Object.defineProperty(detailPanel, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(detailPanel, "scrollHeight", { configurable: true, value: 900 });
    expect(scrollingElement(section)).toBe(detailPanel);

    // Without any scrollable ancestor, fall back to document.scrollingElement.
    const orphan = document.createElement("section");
    document.body.append(orphan);
    expect(scrollingElement(orphan)).toBe(document.scrollingElement);
    orphan.remove();
  } finally {
    detailPanel.remove();
  }
});

it("positions Jump to latest inside the detail panel instead of fixed to the window", async () => {
  const { container, rerender } = render(<Host rows={many(3)} />);
  const s = scroller(container);
  await settle();
  s.set(100);
  rerender(<Host rows={many(4)} />);
  const pill = screen.getByRole("button", { name: "Jump to latest" });
  const wrapper = pill.parentElement;
  expect(wrapper).not.toBeNull();
  expect(wrapper).toHaveClass("absolute", "inset-x-0", "bottom-4", "z-10");
  expect(wrapper).not.toHaveClass("fixed");
});

it("resets scrollTop to 0 when a finished transcript mounts in a previously scrolled container", async () => {
  const { container, rerender } = render(
    <div data-scroller style={{ overflowY: "auto", height: 400 }}>
      <TranscriptView key="j1" rows={many(40)} finished />
    </div>,
  );
  const s = scroller(container);
  await settle();
  s.set(450);
  expect(s.top()).toBe(450);

  rerender(
    <div data-scroller style={{ overflowY: "auto", height: 400 }}>
      <TranscriptView key="j2" rows={many(40)} finished />
    </div>,
  );
  await settle();
  expect(s.top()).toBe(0);
});

it("lets the row detail take the remaining width so a long detail does not shrink the title", () => {
  const tool = row({ id: "tool-0", kind: "tool", text: "Read", state: "completed", input: { file_path: "/repo/src/a.ts" }, durationMs: 1234 });
  render(<TranscriptView rows={[tool]} />);
  const label = trigger(/^Read/);
  expect(within(label).getByText("Read")).toHaveClass("min-w-0", "truncate");
  expect(within(label).getByText("/repo/src/a.ts")).toHaveClass("min-w-0", "flex-1", "truncate");
  expect(within(label).getByText(/1\.2s/)).toHaveClass("ml-auto", "shrink-0");
});
