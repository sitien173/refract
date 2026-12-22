import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { reduceTranscript, type TranscriptRow } from "./reduce";
import { isTestCommand, summarizeTranscript, testStatus } from "./summary";

const row = (over: Partial<TranscriptRow> & Pick<TranscriptRow, "id" | "kind">): TranscriptRow => ({ attempt: 1, text: "", ...over });
const bash = (id: string, command: string, state: string | undefined, output?: string) => row({ id, kind: "tool", text: "Bash", state, input: { command }, output });

describe("isTestCommand", () => {
  it("recognizes common test runners, also after cd and env assignments", () => {
    for (const command of [
      "uv run pytest -n auto -q",
      "cd server && uv run pytest tests/test_a.py",
      "npx --yes pnpm@11.22.0 exec vitest run src/a.test.ts",
      "pnpm test",
      "npm run test -- --watch=false",
      "go test ./...",
      "cargo test",
      "CI=1 python -m pytest",
      "plugin/tests/run.sh",
      "pnpm exec playwright test",
    ])
      expect(isTestCommand(command)).toBe(true);
  });

  it("does not count commands that only read or search for a runner name", () => {
    for (const command of ["grep -rn vitest src", "cat pytest.ini", "git log --grep pytest", "ls", "pnpm run build"]) expect(isTestCommand(command)).toBe(false);
  });
});

describe("testStatus", () => {
  it("passes only on a clear result line or a zero exit status", () => {
    expect(testStatus(bash("t", "pytest", "completed", "....\n5 passed in 1.20s"))).toEqual({ status: "passed", evidence: "5 passed in 1.20s" });
    expect(testStatus(bash("t", "go test ./...", "completed", "ok  \tpkg/a\t0.1s"))).toMatchObject({ status: "passed" });
    expect(testStatus(bash("t", "pytest", "completed", "Exit code 0"))).toEqual({ status: "passed", evidence: "Exit code 0" });
  });

  it("fails on a failing result line or a nonzero exit status", () => {
    expect(testStatus(bash("t", "pytest", "completed", "1 failed, 4 passed in 2s"))).toEqual({ status: "failed", evidence: "1 failed, 4 passed in 2s" });
    expect(testStatus(bash("t", "vitest", "error", " FAIL  src/a.test.ts > works"))).toEqual({ status: "failed", evidence: "FAIL  src/a.test.ts > works" });
    expect(testStatus(bash("t", "make test", "error", "boom\nExit code 2"))).toEqual({ status: "failed", evidence: "Exit code 2" });
  });

  it("claims neither pass nor fail without evidence", () => {
    expect(testStatus(bash("t", "pytest", "completed", "collected 5 items"))).toEqual({ status: "unknown", evidence: null });
    expect(testStatus(bash("t", "pytest", "completed"))).toEqual({ status: "unknown", evidence: null });
    expect(testStatus(bash("t", "pytest", "error", "something broke"))).toEqual({ status: "error", evidence: null });
    // A tool error is never reported as a pass, even when a line says tests passed.
    expect(testStatus(bash("t", "pytest", "error", "5 passed"))).toEqual({ status: "error", evidence: null });
    expect(testStatus(bash("t", "pytest", "running"))).toEqual({ status: "running", evidence: null });
    expect(testStatus(bash("t", "pytest", "interrupted"))).toEqual({ status: "interrupted", evidence: null });
  });
});

describe("summarizeTranscript", () => {
  it("collects tests, changed files, and warnings from the rows", () => {
    const summary = summarizeTranscript([
      row({ id: "assistant-0", kind: "assistant", text: "Running tests" }),
      bash("tool-1", "uv run pytest -q", "completed", "3 passed"),
      bash("tool-2", "ls src", "completed", "a.ts"),
      row({ id: "tool-3", kind: "tool", text: "Edit", state: "completed", input: { file_path: "src/a.ts", old_string: "a", new_string: "b" } }),
      row({ id: "tool-4", kind: "tool", text: "Write", state: "completed", input: { file_path: "src/new.ts", content: "x" } }),
      row({ id: "tool-5", kind: "tool", text: "Edit", state: "error", input: { file_path: "src/failed.ts" }, output: "old_string not found" }),
      row({
        id: "tool-6",
        kind: "tool",
        text: "apply_patch",
        state: "completed",
        input: { patch: "*** Begin Patch\n*** Add File: docs/x.md\n+hi\n*** Delete File: old.txt\n*** End Patch" },
      }),
      row({ id: "file-7", kind: "file", text: "src/a.ts", data: { path: "src/a.ts", change: "modified", evidence: "reported" } }),
      row({ id: "file-8", kind: "file", text: "lib\\win.ts", data: { path: "lib\\win.ts", change: "unknown" } }),
      row({ id: "notice-9", kind: "notice", text: "rate limited, retrying", data: { level: "error", code: "rate_limit" } }),
      row({ id: "tool-10", kind: "tool", text: "Read", state: "interrupted", input: { file_path: "big.log" } }),
    ]);
    expect(summary.tests).toEqual([{ rowId: "tool-1", tool: "Bash", command: "uv run pytest -q", status: "passed", evidence: "3 passed" }]);
    expect(summary.changedFiles).toEqual([
      { path: "src/a.ts", change: "modified", sources: ["Edit", "reported"] },
      { path: "src/new.ts", change: "written", sources: ["Write"] },
      { path: "docs/x.md", change: "added", sources: ["apply_patch"] },
      { path: "old.txt", change: "deleted", sources: ["apply_patch"] },
      { path: "lib\\win.ts", change: null, sources: ["reported"] },
    ]);
    expect(summary.warnings).toEqual([
      { rowId: "tool-5", kind: "tool_error", title: "Edit reported an error", detail: "src/failed.ts · old_string not found" },
      { rowId: "notice-9", kind: "notice", title: "rate limited, retrying", detail: "error · rate_limit" },
      { rowId: "tool-10", kind: "interrupted", title: "Read was interrupted", detail: "big.log" },
    ]);
  });

  it("returns empty lists for a transcript with no tests, changes, or warnings", () => {
    expect(summarizeTranscript([row({ id: "assistant-0", kind: "assistant", text: "hi" })])).toEqual({ tests: [], changedFiles: [], warnings: [] });
  });

  it("summarizes the recorded fixture", () => {
    const text = readFileSync("src/transcript/fixtures/recorded.jsonl", "utf8");
    const rows = reduceTranscript(
      text
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)),
    );
    const summary = summarizeTranscript(rows);
    expect(summary.changedFiles.map((file) => file.path)).toContain("src/app.py");
    expect(summary.warnings.map((warning) => warning.title)).toEqual(expect.arrayContaining(["rate limited, retrying", "resumed"]));
  });
});
