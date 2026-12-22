/** Parses the unified patch from the board diff route into files, hunks, and numbered lines. */

export type DiffLineKind = "context" | "added" | "removed" | "note";

export type DiffLine = {
  kind: DiffLineKind;
  /** The line without its leading sign. */
  text: string;
  oldNumber: number | null;
  newNumber: number | null;
};

export type DiffHunk = {
  header: string;
  /** The text after the closing `@@`, often the enclosing function or heading. */
  section: string;
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  lines: DiffLine[];
  /** False when the patch ends before the line counts in the header are reached. */
  complete: boolean;
};

/** `text` has hunks; the other kinds carry one marker line from the server instead. */
export type DiffFileKind = "text" | "binary" | "generated" | "mode";

export type DiffFile = {
  path: string;
  oldPath: string | null;
  newPath: string | null;
  kind: DiffFileKind;
  note: string | null;
  hunks: DiffHunk[];
  added: number;
  removed: number;
  /** False when the patch may end inside this file. */
  complete: boolean;
};

export type ChangedPath = { path: string; status: string; binary: boolean };

export type ReviewFileState = "complete" | "incomplete" | "missing" | "empty";

/** One changed path joined with its parsed patch, if the patch holds it. */
export type ReviewFile = {
  path: string;
  /** The status from the changed list, or null for a file that only the patch names. */
  status: string | null;
  binary: boolean;
  file: DiffFile | null;
  /** `missing`: not in a cut patch. `empty`: not in a whole patch, so it has no line changes. */
  state: ReviewFileState;
};

const HUNK = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@ ?(.*)$/;
const MARKER = /^(Binary files|Generated file) a\/(.+) and b\/\2 differ$/;
const MODE = /^mode change (\S+) => (\S+) (.+)$/;
const UNKNOWN_PATH = "Unknown file";

function headerPath(raw: string): string | null {
  const value = raw.split("\t")[0] ?? "";
  if (value === "/dev/null") return null;
  return value.startsWith("a/") || value.startsWith("b/") ? value.slice(2) : value;
}

function newFile(oldPath: string | null, newPath: string | null, kind: DiffFileKind = "text", note: string | null = null): DiffFile {
  return { path: newPath ?? oldPath ?? UNKNOWN_PATH, oldPath, newPath, kind, note, hunks: [], added: 0, removed: 0, complete: true };
}

/**
 * Splits a unified patch into files. Each hunk reads exactly the line counts in its header, so a removed line that
 * starts with `--` is never taken for a file header. With `truncated`, the last file is marked incomplete because
 * the cut can fall anywhere after it starts.
 */
export function parseUnifiedDiff(patch: string, options: { truncated?: boolean } = {}): DiffFile[] {
  const files: DiffFile[] = [];
  const lines = patch.split("\n");
  if (lines[lines.length - 1] === "") lines.pop();
  const at: { file: DiffFile | null; hunk: DiffHunk | null; oldLeft: number; newLeft: number; oldNumber: number; newNumber: number } = {
    file: null,
    hunk: null,
    oldLeft: 0,
    newLeft: 0,
    oldNumber: 0,
    newNumber: 0,
  };
  const start = (next: DiffFile) => {
    files.push(next);
    at.file = next;
    at.hunk = null;
    at.oldLeft = 0;
    at.newLeft = 0;
    return next;
  };
  const cutHunk = () => {
    if (at.hunk && (at.oldLeft > 0 || at.newLeft > 0)) {
      at.hunk.complete = false;
      if (at.file) at.file.complete = false;
    }
    at.hunk = null;
    at.oldLeft = 0;
    at.newLeft = 0;
  };

  for (let i = 0; i < lines.length; i++) {
    const line = (lines[i] ?? "").replace(/\r$/, "");
    const { file, hunk } = at;
    if (hunk && file && (at.oldLeft > 0 || at.newLeft > 0)) {
      const sign = line[0];
      if (sign === " " && at.oldLeft > 0 && at.newLeft > 0) {
        hunk.lines.push({ kind: "context", text: line.slice(1), oldNumber: at.oldNumber++, newNumber: at.newNumber++ });
        at.oldLeft--;
        at.newLeft--;
        continue;
      }
      if (sign === "-" && at.oldLeft > 0) {
        hunk.lines.push({ kind: "removed", text: line.slice(1), oldNumber: at.oldNumber++, newNumber: null });
        file.removed++;
        at.oldLeft--;
        continue;
      }
      if (sign === "+" && at.newLeft > 0) {
        hunk.lines.push({ kind: "added", text: line.slice(1), oldNumber: null, newNumber: at.newNumber++ });
        file.added++;
        at.newLeft--;
        continue;
      }
      if (sign === "\\") {
        hunk.lines.push({ kind: "note", text: line.slice(1).trim(), oldNumber: null, newNumber: null });
        continue;
      }
      cutHunk();
    }
    if (line.startsWith("\\") && at.hunk) {
      at.hunk.lines.push({ kind: "note", text: line.slice(1).trim(), oldNumber: null, newNumber: null });
      continue;
    }
    const next = (lines[i + 1] ?? "").replace(/\r$/, "");
    if (line.startsWith("--- ") && next.startsWith("+++ ")) {
      const oldPath = headerPath(line.slice(4));
      const newPath = headerPath(next.slice(4));
      const current = at.file;
      // A `diff --git` header already started this file; the --- and +++ lines give its real paths.
      if (current && current.kind === "text" && current.hunks.length === 0 && current.oldPath === null && current.newPath === null) {
        current.oldPath = oldPath;
        current.newPath = newPath;
        current.path = newPath ?? oldPath ?? UNKNOWN_PATH;
      } else {
        start(newFile(oldPath, newPath));
      }
      i++;
      continue;
    }
    const hunkMatch = HUNK.exec(line);
    if (hunkMatch) {
      const target = at.file ?? start(newFile(null, null));
      const opened: DiffHunk = {
        header: line,
        section: hunkMatch[5] ?? "",
        oldStart: Number(hunkMatch[1]),
        oldCount: hunkMatch[2] === undefined ? 1 : Number(hunkMatch[2]),
        newStart: Number(hunkMatch[3]),
        newCount: hunkMatch[4] === undefined ? 1 : Number(hunkMatch[4]),
        lines: [],
        complete: true,
      };
      target.hunks.push(opened);
      at.hunk = opened;
      at.oldLeft = opened.oldCount;
      at.newLeft = opened.newCount;
      at.oldNumber = opened.oldStart;
      at.newNumber = opened.newStart;
      continue;
    }
    const marker = MARKER.exec(line);
    if (marker) {
      const path = marker[2] ?? UNKNOWN_PATH;
      start(newFile(path, path, marker[1] === "Binary files" ? "binary" : "generated", line));
      continue;
    }
    const mode = MODE.exec(line);
    if (mode) {
      const path = mode[3] ?? UNKNOWN_PATH;
      start(newFile(path, path, "mode", line));
      continue;
    }
    if (line.startsWith("diff --git ")) start(newFile(null, null));
    // Other lines, such as Git's `index` and `new file mode` headers, carry nothing that the view shows.
  }
  cutHunk();
  const last = files[files.length - 1];
  if (options.truncated && last) {
    last.complete = false;
    const lastHunk = last.hunks[last.hunks.length - 1];
    if (lastHunk && !patch.endsWith("\n")) lastHunk.complete = false;
  }
  return files;
}

/**
 * Joins the server's changed list with the parsed patch, in the changed-list order. A file that only the patch names
 * comes last. The changed list is never cut, so it is the full set of changed paths even when the patch is.
 */
export function reviewFiles(changed: readonly ChangedPath[], files: readonly DiffFile[], truncated: boolean): ReviewFile[] {
  const byPath = new Map<string, DiffFile>();
  for (const item of files) if (!byPath.has(item.path)) byPath.set(item.path, item);
  const used = new Set<string>();
  const result: ReviewFile[] = changed.map((item) => {
    const parsed = byPath.get(item.path) ?? null;
    if (parsed) used.add(item.path);
    const state: ReviewFileState = parsed ? (parsed.complete ? "complete" : "incomplete") : truncated ? "missing" : "empty";
    return { path: item.path, status: item.status, binary: item.binary, file: parsed, state };
  });
  for (const item of files) {
    if (used.has(item.path)) continue;
    used.add(item.path);
    result.push({ path: item.path, status: null, binary: item.kind === "binary", file: item, state: item.complete ? "complete" : "incomplete" });
  }
  return result;
}

export function diffTotals(files: readonly ReviewFile[]): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  for (const item of files) {
    added += item.file?.added ?? 0;
    removed += item.file?.removed ?? 0;
  }
  return { added, removed };
}
