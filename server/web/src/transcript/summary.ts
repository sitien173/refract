import { brief, clip } from "./brief";
import { isEditTool, isErrorState } from "./groups";
import type { TranscriptRow } from "./reduce";

/**
 * - passed / failed: an exit status or a clear result line in the output says so.
 * - error: the tool reported an error, but the output shows no failing exit status or result line.
 * - unknown: the command finished without an exit status or a result line.
 */
export type TestStatus = "passed" | "failed" | "error" | "running" | "interrupted" | "unknown";

export type TestRun = {
  rowId: string;
  tool: string;
  command: string;
  status: TestStatus;
  /** The output line that decided the status, when one did. */
  evidence: string | null;
};

export type ChangedFile = {
  path: string;
  /** added, modified, deleted, or written; null when the transcript does not say. */
  change: string | null;
  /** Tool names and `reported` for file change events, in first-seen order. */
  sources: string[];
};

export type TranscriptWarning = {
  rowId: string;
  kind: "tool_error" | "interrupted" | "notice" | "event";
  title: string;
  detail: string;
};

export type TranscriptSummary = {
  tests: TestRun[];
  changedFiles: ChangedFile[];
  warnings: TranscriptWarning[];
};

const TEST_RUNNER = new RegExp(
  [
    String.raw`(?:^|[\s/])(?:pytest|py\.test|vitest|jest|mocha|rspec|phpunit|ctest|tox|nox|unittest)(?:\s|$)`,
    String.raw`\b(?:npm|pnpm|yarn|bun|deno)\s+(?:run\s+)?(?:test|e2e)\b`,
    String.raw`\b(?:go|cargo|dotnet|mvn|gradle|gradlew|mix|swift|make|just)\s+test\b`,
    String.raw`\bplaywright\s+test\b`,
    String.raw`(?:^|[\s/])tests?/[\w./-]*\.sh\b`,
  ].join("|"),
);
/** Commands that only read or search text; a test runner name in their arguments is not a test run. */
const READERS = new Set(["grep", "rg", "cat", "echo", "ls", "find", "git", "head", "tail", "sed", "awk", "wc", "which", "type", "less", "more", "printf"]);

const EXIT_STATUS = /\b(?:exit(?:ed)?(?:\s+with)?(?:\s+code|\s+status)?|exit_code|returncode)\s*[:=]?\s*(-?\d+)\b/i;
const FAIL_LINES = [/\b[1-9]\d* (?:failed|failing)\b/i, /^\s*(?:FAIL|FAILED)\b/m, /\btest result: FAILED\b/, /^--- FAIL\b/m];
const PASS_LINES = [/\b[1-9]\d* passed\b/i, /\btest result: ok\b/, /^ok\s+\S+/m, /^\s*PASS\b/m, /\b[1-9]\d* passing\b/, /\b(?:all )?tests? passed\b/i];

function commandOf(input: unknown): string {
  if (typeof input === "string") return input;
  if (input && typeof input === "object") {
    const record = input as Record<string, unknown>;
    for (const key of ["command", "cmd"]) {
      const value = record[key];
      if (typeof value === "string") return value;
      if (Array.isArray(value) && value.every((part) => typeof part === "string")) return value.join(" ");
    }
  }
  return "";
}

/** True when one segment of the command runs a test runner, rather than reading a file that names one. */
export function isTestCommand(command: string): boolean {
  return command.split(/&&|\|\||;|\||\n/).some((segment) => {
    const words = segment
      .trim()
      .split(/\s+/)
      .filter((word) => !/^\w+=/.test(word));
    const first = words[0] ?? "";
    return !READERS.has(first) && TEST_RUNNER.test(words.join(" "));
  });
}

function lineOf(output: string, index: number): string {
  const start = output.lastIndexOf("\n", index) + 1;
  const end = output.indexOf("\n", index);
  return clip(output.slice(start, end === -1 ? undefined : end));
}

function firstMatch(output: string, patterns: readonly RegExp[]): string | null {
  for (const pattern of patterns) {
    const match = pattern.exec(output);
    if (match) return lineOf(output, match.index + (match[0].length - match[0].trimStart().length));
  }
  return null;
}

/** The test status that the row's own state and output support, and the line that shows it. */
export function testStatus(row: TranscriptRow): { status: TestStatus; evidence: string | null } {
  if (row.state === "running") return { status: "running", evidence: null };
  if (row.state === "interrupted") return { status: "interrupted", evidence: null };
  const output = row.output ?? "";
  const failed = firstMatch(output, FAIL_LINES);
  if (failed) return { status: "failed", evidence: failed };
  const exit = EXIT_STATUS.exec(output);
  if (exit && Number(exit[1]) !== 0) return { status: "failed", evidence: lineOf(output, exit.index) };
  // A tool error with no failing line is not proof of a test failure, and never a pass.
  if (isErrorState(row.state)) return { status: "error", evidence: null };
  const passed = firstMatch(output, PASS_LINES);
  if (passed) return { status: "passed", evidence: passed };
  if (exit) return { status: "passed", evidence: lineOf(output, exit.index) };
  return { status: "unknown", evidence: null };
}

const PATCH_FILE = /^\*\*\* (Add|Update|Delete) File: (.+)$|^\*\*\* Move to: (.+)$/gm;
const PATCH_CHANGE: Record<string, string> = { Add: "added", Update: "modified", Delete: "deleted" };
const PATH_KEYS = ["file_path", "path", "notebook_path", "filePath", "target_file"] as const;

function patchText(input: unknown): string {
  if (typeof input === "string") return input;
  if (input && typeof input === "object") {
    for (const key of ["patch", "input", "command", "diff"]) {
      const value = (input as Record<string, unknown>)[key];
      if (typeof value === "string" && value.includes("*** ")) return value;
    }
  }
  return "";
}

/** Paths an edit tool call names, with the change when the call shows it. */
function editedPaths(row: TranscriptRow): { path: string; change: string | null }[] {
  const input = row.input;
  const found: { path: string; change: string | null }[] = [];
  for (const match of patchText(input).matchAll(PATCH_FILE)) {
    const [, verb, path, moved] = match;
    if (path) found.push({ path: path.trim(), change: verb ? (PATCH_CHANGE[verb] ?? null) : null });
    else if (moved) found.push({ path: moved.trim(), change: "added" });
  }
  if (found.length > 0 || !input || typeof input !== "object") return found;
  const record = input as Record<string, unknown>;
  for (const key of PATH_KEYS) {
    const value = record[key];
    if (typeof value === "string" && value.trim()) {
      const name = row.text.trim().toLowerCase();
      return [{ path: value.trim(), change: name === "write" || name === "write_file" || name === "create_file" ? "written" : "modified" }];
    }
  }
  return found;
}

/**
 * Tests, changed files, and warnings that the transcript rows show. Nothing is inferred
 * beyond the rows: a test passes or fails only on an exit status or a clear result line.
 */
export function summarizeTranscript(rows: readonly TranscriptRow[]): TranscriptSummary {
  const tests: TestRun[] = [];
  const files = new Map<string, ChangedFile>();
  const warnings: TranscriptWarning[] = [];

  const addFile = (path: string, change: string | null, source: string) => {
    const key = path.replace(/\\/g, "/");
    const existing = files.get(key);
    if (!existing) {
      files.set(key, { path, change, sources: [source] });
      return;
    }
    if (change) existing.change = change;
    if (!existing.sources.includes(source)) existing.sources.push(source);
  };

  for (const row of rows) {
    if (row.kind === "tool") {
      const command = commandOf(row.input);
      if (command && isTestCommand(command)) tests.push({ rowId: row.id, tool: row.text, command, ...testStatus(row) });
      if (isEditTool(row.text) && !isErrorState(row.state) && row.state !== "running" && row.state !== "interrupted") {
        for (const { path, change } of editedPaths(row)) addFile(path, change, row.text);
      }
      if (isErrorState(row.state)) {
        const output = row.output ? clip(row.output) : "";
        warnings.push({ rowId: row.id, kind: "tool_error", title: `${row.text} reported an error`, detail: [brief(row.input), output].filter(Boolean).join(" · ") });
      } else if (row.state === "interrupted") {
        warnings.push({ rowId: row.id, kind: "interrupted", title: `${row.text} was interrupted`, detail: brief(row.input) });
      }
      continue;
    }
    if (row.kind === "file") {
      const path = typeof row.data?.path === "string" && row.data.path ? row.data.path : row.text;
      const change = typeof row.data?.change === "string" && row.data.change !== "unknown" ? row.data.change : null;
      if (path) addFile(path, change, "reported");
      continue;
    }
    if (row.kind === "notice") {
      const level = typeof row.data?.level === "string" ? row.data.level : null;
      const code = typeof row.data?.code === "string" ? row.data.code : null;
      warnings.push({ rowId: row.id, kind: "notice", title: clip(row.text), detail: [level, code].filter(Boolean).join(" · ") });
      continue;
    }
    if (/error/i.test(row.kind)) warnings.push({ rowId: row.id, kind: "event", title: row.kind, detail: clip(row.text) });
  }

  return { tests, changedFiles: [...files.values()], warnings };
}
