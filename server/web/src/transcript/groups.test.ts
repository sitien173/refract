import { describe, expect, it } from "vitest";
import { filterCounts, groupRows, isEditTool, isErrorRow, isErrorState, matchesFilter } from "./groups";
import type { TranscriptRow } from "./reduce";

const row = (over: Partial<TranscriptRow> & Pick<TranscriptRow, "id" | "kind">): TranscriptRow => ({ attempt: 1, text: "", ...over });
const ids = (items: ReturnType<typeof groupRows>) => items.map((item) => (item.type === "group" ? `${item.id}[${item.rows.map((r) => r.id).join(",")}]` : item.row.id));

describe("isErrorState", () => {
  it("matches error and failed states but not interrupted or completed", () => {
    expect(isErrorState("error")).toBe(true);
    expect(isErrorState("failed")).toBe(true);
    expect(isErrorState("interrupted")).toBe(false);
    expect(isErrorState("completed")).toBe(false);
    expect(isErrorState(undefined)).toBe(false);
  });
});

describe("isEditTool", () => {
  it("recognizes file-writing tools across backends and ignores readers", () => {
    for (const name of ["Edit", "Write", "MultiEdit", "NotebookEdit", "apply_patch", "str_replace_editor", "write-file"]) expect(isEditTool(name)).toBe(true);
    for (const name of ["Read", "Bash", "Grep", "WebFetch"]) expect(isEditTool(name)).toBe(false);
  });
});

describe("matchesFilter", () => {
  it("puts each kind of row under the right filter", () => {
    const failed = row({ id: "tool-0", kind: "tool", text: "Bash", state: "error" });
    const edit = row({ id: "tool-1", kind: "tool", text: "Edit", state: "completed" });
    const file = row({ id: "file-2", kind: "file", text: "a.ts" });
    const errorNotice = row({ id: "notice-3", kind: "notice", text: "x", data: { level: "error" } });
    const infoNotice = row({ id: "notice-4", kind: "notice", text: "y", data: { level: "info" } });
    const thinking = row({ id: "thinking-5", kind: "thinking", text: "z" });
    expect(matchesFilter(failed, "tools")).toBe(true);
    expect(matchesFilter(failed, "errors")).toBe(true);
    expect(matchesFilter(edit, "changes")).toBe(true);
    expect(matchesFilter(edit, "errors")).toBe(false);
    expect(matchesFilter(file, "changes")).toBe(true);
    expect(isErrorRow(errorNotice)).toBe(true);
    expect(isErrorRow(infoNotice)).toBe(false);
    expect(matchesFilter(thinking, "messages")).toBe(true);
    expect(filterCounts([failed, edit, file, errorNotice, infoNotice, thinking])).toEqual({ all: 6, messages: 1, tools: 2, errors: 2, changes: 2 });
  });
});

describe("groupRows", () => {
  const rows = [
    row({ id: "assistant-0", kind: "assistant", text: "a" }),
    row({ id: "tool-1", kind: "tool", text: "Read", state: "completed" }),
    row({ id: "tool-2", kind: "tool", text: "Edit", state: "completed" }),
    row({ id: "tool-3", kind: "tool", text: "Bash", state: "error" }),
    row({ id: "assistant-4", kind: "assistant", text: "b" }),
    row({ id: "tool-5", kind: "tool", text: "Edit", state: "completed" }),
    row({ id: "tool-6", kind: "tool", text: "Read", state: "completed", attempt: 2 }),
    row({ id: "tool-7", kind: "tool", text: "Read", state: "completed", attempt: 2 }),
  ];

  it("folds runs of two or more tools of one attempt and keeps single tools as rows", () => {
    expect(ids(groupRows(rows))).toEqual(["assistant-0", "group-tool-1[tool-1,tool-2,tool-3]", "assistant-4", "tool-5", "group-tool-6[tool-6,tool-7]"]);
  });

  it("filters inside a run without joining runs that a message separates", () => {
    expect(ids(groupRows(rows, "changes"))).toEqual(["tool-2", "tool-5"]);
    expect(ids(groupRows(rows, "tools"))).toEqual(["group-tool-1[tool-1,tool-2,tool-3]", "tool-5", "group-tool-6[tool-6,tool-7]"]);
    expect(ids(groupRows(rows, "messages"))).toEqual(["assistant-0", "assistant-4"]);
  });

  it("keeps a group id stable as more tools join the run", () => {
    const more = [...rows, row({ id: "tool-8", kind: "tool", text: "Bash", state: "running", attempt: 2 })];
    expect(ids(groupRows(more)).at(-1)).toBe("group-tool-6[tool-6,tool-7,tool-8]");
  });
});
