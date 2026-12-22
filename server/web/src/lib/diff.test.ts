import { describe, expect, it } from "vitest";
import { diffTotals, parseUnifiedDiff, reviewFiles } from "./diff";

const TWO_FILES = [
  "--- a/src/a.py",
  "+++ b/src/a.py",
  "@@ -10,4 +10,5 @@ def setup():",
  " keep one",
  "-old line",
  "+new line",
  "+another line",
  " keep two",
  " keep three",
  "--- /dev/null",
  "+++ b/docs/new.md",
  "@@ -0,0 +1,2 @@",
  "+# Title",
  "+Body",
  "",
].join("\n");

describe("parseUnifiedDiff", () => {
  it("splits files and hunks and numbers old and new lines", () => {
    const files = parseUnifiedDiff(TWO_FILES);
    expect(files.map((file) => [file.path, file.added, file.removed, file.complete])).toEqual([
      ["src/a.py", 2, 1, true],
      ["docs/new.md", 2, 0, true],
    ]);
    const hunk = files[0]?.hunks[0];
    expect(hunk).toMatchObject({ oldStart: 10, oldCount: 4, newStart: 10, newCount: 5, section: "def setup():", complete: true });
    expect(hunk?.lines.map((line) => [line.kind, line.oldNumber, line.newNumber, line.text])).toEqual([
      ["context", 10, 10, "keep one"],
      ["removed", 11, null, "old line"],
      ["added", null, 11, "new line"],
      ["added", null, 12, "another line"],
      ["context", 12, 13, "keep two"],
      ["context", 13, 14, "keep three"],
    ]);
    expect(files[1]).toMatchObject({ oldPath: null, newPath: "docs/new.md" });
  });

  it("reads a removed line that starts with -- and an added line that starts with ++ as hunk lines", () => {
    const patch = ["--- a/notes.sql", "+++ b/notes.sql", "@@ -1,2 +1,2 @@", "--- comment", "+++ counter", " select 1;", ""].join("\n");
    const [file] = parseUnifiedDiff(patch);
    expect(file?.hunks[0]?.lines.map((line) => [line.kind, line.text])).toEqual([
      ["removed", "-- comment"],
      ["added", "++ counter"],
      ["context", "select 1;"],
    ]);
    expect(parseUnifiedDiff(patch)).toHaveLength(1);
  });

  it("names a deleted file by its old path", () => {
    const [file] = parseUnifiedDiff(["--- a/gone.txt", "+++ /dev/null", "@@ -1 +0,0 @@", "-bye", ""].join("\n"));
    expect(file).toMatchObject({ path: "gone.txt", oldPath: "gone.txt", newPath: null, removed: 1, added: 0 });
    expect(file?.hunks[0]).toMatchObject({ oldCount: 1, newCount: 0 });
  });

  it("keeps the no-newline marker as a note line", () => {
    const [file] = parseUnifiedDiff(["--- a/x", "+++ b/x", "@@ -1 +1 @@", "-a", "\\ No newline at end of file", "+b", "\\ No newline at end of file", ""].join("\n"));
    expect(file?.hunks[0]?.lines.map((line) => line.kind)).toEqual(["removed", "note", "added", "note"]);
    expect(file?.hunks[0]?.lines[1]?.text).toBe("No newline at end of file");
  });

  it("reads binary, generated, and mode-change markers as files without hunks", () => {
    const files = parseUnifiedDiff(
      ["Binary files a/logo.png and b/logo.png differ", "Generated file a/dist/app.js and b/dist/app.js differ", "mode change 644 => 755 run.sh", ""].join("\n"),
    );
    expect(files.map((file) => [file.path, file.kind, file.hunks.length])).toEqual([
      ["logo.png", "binary", 0],
      ["dist/app.js", "generated", 0],
      ["run.sh", "mode", 0],
    ]);
    expect(files[0]?.note).toBe("Binary files a/logo.png and b/logo.png differ");
  });

  it("takes the paths of a Git-style file from its --- and +++ lines", () => {
    const patch = ["diff --git a/src/b.ts b/src/b.ts", "index 123..456 100644", "--- a/src/b.ts", "+++ b/src/b.ts", "@@ -1 +1 @@", "-x", "+y", ""].join("\n");
    const files = parseUnifiedDiff(patch);
    expect(files).toHaveLength(1);
    expect(files[0]).toMatchObject({ path: "src/b.ts", added: 1, removed: 1 });
  });

  it("marks a hunk cut short, and the last file of a truncated patch, as incomplete", () => {
    const patch = ["--- a/one", "+++ b/one", "@@ -1,1 +1,1 @@", "-a", "+b", "--- a/two", "+++ b/two", "@@ -1,3 +1,3 @@", " x", "-y"].join("\n");
    const files = parseUnifiedDiff(patch, { truncated: true });
    expect(files.map((file) => [file.path, file.complete])).toEqual([
      ["one", true],
      ["two", false],
    ]);
    expect(files[1]?.hunks[0]?.complete).toBe(false);
  });

  it("returns no files for an empty patch", () => {
    expect(parseUnifiedDiff("")).toEqual([]);
  });
});

describe("reviewFiles", () => {
  const files = parseUnifiedDiff(TWO_FILES);

  it("keeps the changed-list order and marks files absent from a cut patch as missing", () => {
    const changed = [
      { path: "docs/new.md", status: "added", binary: false },
      { path: "src/a.py", status: "modified", binary: false },
      { path: "zzz.txt", status: "modified", binary: false },
    ];
    const joined = reviewFiles(changed, files, true);
    expect(joined.map((item) => [item.path, item.status, item.state])).toEqual([
      ["docs/new.md", "added", "complete"],
      ["src/a.py", "modified", "complete"],
      ["zzz.txt", "modified", "missing"],
    ]);
    expect(reviewFiles(changed, files, false)[2]?.state).toBe("empty");
  });

  it("adds a file that only the patch names, with an unknown status", () => {
    const joined = reviewFiles([{ path: "src/a.py", status: "modified", binary: false }], files, false);
    expect(joined.map((item) => [item.path, item.status])).toEqual([
      ["src/a.py", "modified"],
      ["docs/new.md", null],
    ]);
    expect(diffTotals(joined)).toEqual({ added: 4, removed: 1 });
  });
});
