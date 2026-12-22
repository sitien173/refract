import type { TranscriptRow } from "./reduce";

export type TranscriptFilter = "all" | "messages" | "tools" | "errors" | "changes";

export const TRANSCRIPT_FILTERS: readonly { value: TranscriptFilter; label: string }[] = [
  { value: "all", label: "All" },
  { value: "messages", label: "Messages" },
  { value: "tools", label: "Tools" },
  { value: "errors", label: "Errors" },
  { value: "changes", label: "Changes" },
];

/** Tool names that write files, compared lowercase with spaces and hyphens read as underscores. */
const EDIT_TOOLS = new Set([
  "edit",
  "write",
  "multiedit",
  "notebookedit",
  "apply_patch",
  "applypatch",
  "str_replace_editor",
  "str_replace_based_edit_tool",
  "create_file",
  "write_file",
  "edit_file",
  "file_change",
]);

/** "error" or "failed"; "interrupted" is not an error state even though it contains "err". */
export const isErrorState = (state: string | undefined) => state !== undefined && /error|fail/i.test(state);

export function isEditTool(name: string): boolean {
  return EDIT_TOOLS.has(
    name
      .trim()
      .toLowerCase()
      .replace(/[\s-]+/g, "_"),
  );
}

/** A tool that reported an error, an error notice, or an unrecognized event whose kind names an error. */
export function isErrorRow(row: TranscriptRow): boolean {
  if (row.kind === "tool") return isErrorState(row.state);
  if (row.kind === "notice") return row.data?.level === "error";
  return /error/i.test(row.kind);
}

export function matchesFilter(row: TranscriptRow, filter: TranscriptFilter): boolean {
  switch (filter) {
    case "all":
      return true;
    case "messages":
      return row.kind === "assistant" || row.kind === "thinking";
    case "tools":
      return row.kind === "tool";
    case "errors":
      return isErrorRow(row);
    case "changes":
      return row.kind === "file" || (row.kind === "tool" && isEditTool(row.text));
  }
}

export function filterCounts(rows: readonly TranscriptRow[]): Record<TranscriptFilter, number> {
  const counts: Record<TranscriptFilter, number> = { all: 0, messages: 0, tools: 0, errors: 0, changes: 0 };
  for (const row of rows) {
    for (const { value } of TRANSCRIPT_FILTERS) if (matchesFilter(row, value)) counts[value] += 1;
  }
  return counts;
}

export type TranscriptItem = { type: "row"; row: TranscriptRow } | { type: "group"; id: string; rows: TranscriptRow[] };

/**
 * Rows to show for a filter, with each run of two or more consecutive tool calls of one
 * attempt folded into a group. Runs are found in the full sequence before filtering, so a
 * filter never joins tools that a message separates, and a group keeps the id of its run.
 */
export function groupRows(rows: readonly TranscriptRow[], filter: TranscriptFilter = "all"): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  let run: TranscriptRow[] = [];
  const flush = () => {
    const first = run[0];
    if (!first) return;
    const members = run.filter((row) => matchesFilter(row, filter));
    const only = members[0];
    if (members.length >= 2) items.push({ type: "group", id: `group-${first.id}`, rows: members });
    else if (only) items.push({ type: "row", row: only });
    run = [];
  };
  for (const row of rows) {
    if (row.kind === "tool") {
      const first = run[0];
      if (first && first.attempt !== row.attempt) flush();
      run.push(row);
      continue;
    }
    flush();
    if (matchesFilter(row, filter)) items.push({ type: "row", row });
  }
  flush();
  return items;
}
