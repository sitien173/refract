import { useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import type { BoardCheckpoint, BoardDiff } from "../../api";
import { type DiffHunk, type DiffLine, diffTotals, parseUnifiedDiff, type ReviewFile, reviewFiles } from "../../lib/diff";
import { Alert, Chevron, HEADING, SELECT, StatusBadge, SUBHEADING } from "./common";

export type DiffRange = { base: string; target: string };

export type DiffSectionProps = {
  boardId: string;
  checkpoints: BoardCheckpoint[];
  diff: BoardDiff | null;
  diffLoading?: boolean;
  diffError?: string | null;
  onDiff: (range: DiffRange) => void;
};

/** Files open by default up to this count; a longer list starts closed so the page stays short. */
const OPEN_FILES_LIMIT = 3;

function checkpointName(item: BoardCheckpoint) {
  return `${item.label}${item.phase == null ? "" : ` (phase ${item.phase})`} · ${item.created_at}`;
}

const fileAnchor = (index: number) => `board-diff-file-${index}`;

const LINE_CLASS: Record<DiffLine["kind"], string> = {
  added: "bg-success/12",
  removed: "bg-error-surface",
  context: "",
  note: "text-muted-foreground italic",
};
const SIGN: Record<DiffLine["kind"], string> = { added: "+", removed: "-", context: " ", note: "\\" };
const SIGN_LABEL: Record<DiffLine["kind"], string> = { added: "Added", removed: "Removed", context: "Unchanged", note: "Note" };

function Counts({ added, removed }: { added: number; removed: number }) {
  return (
    <span className="inline-flex shrink-0 items-center gap-2 font-mono text-sm tabular-nums">
      <span aria-hidden="true" className="text-success">
        +{added}
      </span>
      <span className="sr-only">
        {added} added {added === 1 ? "line" : "lines"}
      </span>
      <span aria-hidden="true" className="text-error-foreground">
        -{removed}
      </span>
      <span className="sr-only">
        {removed} removed {removed === 1 ? "line" : "lines"}
      </span>
    </span>
  );
}

function Hunk({ hunk, index }: { hunk: DiffHunk; index: number }) {
  const [open, setOpen] = useState(true);
  return (
    <Collapsible open={open} onOpenChange={setOpen} className="overflow-hidden rounded-md border border-border">
      <CollapsibleTrigger className="min-h-9 bg-muted px-2 py-1 font-mono text-sm break-all text-foreground" aria-label={`Hunk ${index + 1}: ${hunk.header}`}>
        <Chevron />
        <span className="min-w-0">{hunk.header}</span>
      </CollapsibleTrigger>
      {hunk.complete ? null : <p className="callout callout-warning rounded-none">This hunk is incomplete: the patch ends before its last line.</p>}
      <CollapsibleContent>
        <table className="w-full table-fixed border-collapse font-mono text-sm">
          <caption className="sr-only">
            Lines of hunk {index + 1}, {hunk.header}
          </caption>
          <colgroup>
            <col className="w-14" />
            <col className="w-14" />
            <col className="w-6" />
            <col />
          </colgroup>
          <thead className="sr-only">
            <tr>
              <th scope="col">Old line</th>
              <th scope="col">New line</th>
              <th scope="col">Change</th>
              <th scope="col">Text</th>
            </tr>
          </thead>
          <tbody>
            {hunk.lines.map((line, lineIndex) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: a hunk line has no ID, and its position is stable.
              <tr key={lineIndex} className={LINE_CLASS[line.kind]}>
                <td className="px-1 py-0.5 text-right align-top text-muted-foreground tabular-nums select-none">{line.oldNumber ?? ""}</td>
                <td className="px-1 py-0.5 text-right align-top text-muted-foreground tabular-nums select-none">{line.newNumber ?? ""}</td>
                <td className="px-1 py-0.5 text-center align-top font-semibold select-none">
                  <span aria-hidden="true">{SIGN[line.kind]}</span>
                  <span className="sr-only">{SIGN_LABEL[line.kind]}</span>
                </td>
                <td className="px-1 py-0.5 align-top break-all whitespace-pre-wrap">{line.text}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </CollapsibleContent>
    </Collapsible>
  );
}

function stateNote(item: ReviewFile): { text: string; tone: "warning" | "muted" } | null {
  if (item.state === "incomplete") return { text: "Incomplete: the patch was cut inside this file.", tone: "warning" };
  if (item.state === "missing") return { text: "Not in the patch: the patch was cut before this file.", tone: "warning" };
  if (item.state === "empty") return { text: "The patch has no lines for this file.", tone: "muted" };
  return null;
}

function FileDiff({ item, index, open, onOpenChange }: { item: ReviewFile; index: number; open: boolean; onOpenChange: (open: boolean) => void }) {
  const note = stateNote(item);
  const parsed = item.file;
  return (
    <li id={fileAnchor(index)} className="min-w-0 rounded-md border border-border">
      <Collapsible open={open} onOpenChange={onOpenChange}>
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 p-2">
          <CollapsibleTrigger className="min-h-9 w-auto min-w-0 flex-1 rounded-md font-mono text-sm font-medium break-all" aria-label={item.path}>
            <Chevron />
            <span className="min-w-0">{item.path}</span>
          </CollapsibleTrigger>
          <span className="flex flex-wrap items-center gap-2">
            <StatusBadge tone="muted">{item.status ?? "Status unknown"}</StatusBadge>
            {item.binary ? <StatusBadge tone="muted">Binary</StatusBadge> : null}
            {item.state === "incomplete" || item.state === "missing" ? <StatusBadge tone="warning">{item.state === "missing" ? "Missing" : "Incomplete"}</StatusBadge> : null}
            <Counts added={parsed?.added ?? 0} removed={parsed?.removed ?? 0} />
          </span>
        </div>
        <CollapsibleContent className="flex flex-col gap-2 border-t border-border p-2">
          {note ? <p className={note.tone === "warning" ? "callout callout-warning" : "callout"}>{note.text}</p> : null}
          {parsed?.note ? <p className="font-mono text-sm break-all">{parsed.note}</p> : null}
          {parsed?.hunks.map((hunk, hunkIndex) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: two hunks can share a header, and their order is stable.
            <Hunk key={hunkIndex} hunk={hunk} index={hunkIndex} />
          ))}
        </CollapsibleContent>
      </Collapsible>
    </li>
  );
}

function DiffView({ diff }: { diff: BoardDiff }) {
  const files = useMemo(() => reviewFiles(diff.changed, parseUnifiedDiff(diff.patch, { truncated: diff.truncated }), diff.truncated), [diff]);
  const totals = diffTotals(files);
  const defaultOpen = () => new Set(files.length <= OPEN_FILES_LIMIT ? files.map((item) => item.path) : []);
  const [open, setOpen] = useState<Set<string>>(defaultOpen);
  const [shownFiles, setShownFiles] = useState(files);
  if (shownFiles !== files) {
    // A new diff resets which files are open.
    setShownFiles(files);
    setOpen(defaultOpen());
  }
  const [rawOpen, setRawOpen] = useState(false);
  const toggle = (path: string, next: boolean) =>
    setOpen((prev) => {
      const copy = new Set(prev);
      if (next) copy.add(path);
      else copy.delete(path);
      return copy;
    });
  const reveal = (path: string, index: number) => {
    toggle(path, true);
    document.getElementById(fileAnchor(index))?.scrollIntoView({ block: "start" });
  };
  return (
    <section aria-labelledby="board-diff-heading" className="flex min-w-0 flex-col gap-3">
      <h3 id="board-diff-heading" className={SUBHEADING}>
        Diff
      </h3>
      {diff.truncated ? (
        <div role="alert" className="callout callout-warning flex flex-col gap-1 border border-warning">
          <p className="font-semibold">The patch is cut at 256 KiB.</p>
          <p>Later files can be missing or incomplete. The list of changed files is complete; files marked Missing or Incomplete are not fully shown.</p>
        </div>
      ) : null}
      {files.length === 0 ? (
        <p className="text-sm">No changed files.</p>
      ) : (
        <>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="flex flex-wrap items-center gap-2 text-sm">
              <span>
                {files.length} changed {files.length === 1 ? "file" : "files"}
              </span>
              <Counts added={totals.added} removed={totals.removed} />
            </p>
            <span className="flex gap-2">
              <Button variant="outline" size="sm" onClick={() => setOpen(new Set(files.map((item) => item.path)))}>
                Expand all files
              </Button>
              <Button variant="outline" size="sm" onClick={() => setOpen(new Set())}>
                Collapse all files
              </Button>
            </span>
          </div>
          <nav aria-label="Changed files">
            <ul className="flex flex-col divide-y divide-border rounded-md border border-border text-sm">
              {files.map((item, index) => (
                <li key={item.path} className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 px-3 py-2">
                  <button type="button" className="min-w-0 text-left font-mono break-all text-primary underline-offset-4 hover:underline" onClick={() => reveal(item.path, index)}>
                    {item.path}
                  </button>
                  <span className="flex flex-wrap items-center gap-2">
                    <span>{item.status ?? "Status unknown"}</span>
                    {item.binary ? <StatusBadge tone="muted">Binary</StatusBadge> : null}
                    {item.state === "incomplete" || item.state === "missing" ? (
                      <StatusBadge tone="warning">{item.state === "missing" ? "Missing" : "Incomplete"}</StatusBadge>
                    ) : null}
                    <Counts added={item.file?.added ?? 0} removed={item.file?.removed ?? 0} />
                  </span>
                </li>
              ))}
            </ul>
          </nav>
          <ol aria-label="File diffs" className="flex flex-col gap-3">
            {files.map((item, index) => (
              <FileDiff key={item.path} item={item} index={index} open={open.has(item.path)} onOpenChange={(next) => toggle(item.path, next)} />
            ))}
          </ol>
        </>
      )}
      {diff.patch ? (
        <Collapsible open={rawOpen} onOpenChange={setRawOpen} className="flex flex-col gap-2">
          <CollapsibleTrigger className="min-h-10 rounded-md text-sm font-semibold">
            <Chevron />
            Raw patch
          </CollapsibleTrigger>
          <CollapsibleContent>
            <pre className="max-h-[32rem] overflow-y-auto rounded-md bg-muted p-3 font-mono text-xs break-all whitespace-pre-wrap">{diff.patch}</pre>
          </CollapsibleContent>
        </Collapsible>
      ) : null}
    </section>
  );
}

/** The checkpoint list, the diff form, and the parsed diff. */
export function DiffSection({ boardId, checkpoints, diff, diffLoading, diffError, onDiff }: DiffSectionProps) {
  const first = checkpoints[0]?.id ?? "";
  const last = checkpoints[checkpoints.length - 1]?.id ?? "";
  const [listOpen, setListOpen] = useState(checkpoints.length <= OPEN_FILES_LIMIT);
  return (
    <section id="board-diff" tabIndex={-1} aria-labelledby="board-checkpoints-heading" className="flex min-w-0 flex-col gap-4 rounded-lg bg-card p-4 shadow-card sm:p-5">
      <h2 id="board-checkpoints-heading" className={HEADING}>
        Checkpoints and diff
      </h2>
      {checkpoints.length === 0 ? (
        <p className="text-sm text-muted-foreground">No checkpoints yet.</p>
      ) : (
        <Collapsible open={listOpen} onOpenChange={setListOpen} className="flex flex-col gap-2">
          <CollapsibleTrigger className="min-h-10 rounded-md text-sm font-semibold">
            <Chevron />
            Checkpoints ({checkpoints.length})
          </CollapsibleTrigger>
          <CollapsibleContent>
            <ul aria-label="Checkpoints" className="flex flex-col divide-y divide-border text-sm">
              {checkpoints.map((item) => (
                <li key={item.id} className="flex flex-wrap justify-between gap-2 py-2">
                  <span className="font-medium break-words">{checkpointName(item)}</span>
                  <span className="text-muted-foreground">
                    {item.files.toLocaleString("en-US")} files · {item.bytes.toLocaleString("en-US")} bytes
                  </span>
                </li>
              ))}
            </ul>
          </CollapsibleContent>
        </Collapsible>
      )}
      <form
        key={`${boardId}-${first}-${last}`}
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          const data = new FormData(e.currentTarget);
          onDiff({ base: String(data.get("base") ?? ""), target: String(data.get("target") ?? "") });
        }}
      >
        <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
          Base checkpoint
          <select name="base" defaultValue={first} className={SELECT}>
            {checkpoints.map((item) => (
              <option key={item.id} value={item.id}>
                {checkpointName(item)}
              </option>
            ))}
          </select>
        </label>
        <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
          Target checkpoint
          <select name="target" defaultValue={last} className={SELECT}>
            {checkpoints.map((item) => (
              <option key={item.id} value={item.id}>
                {checkpointName(item)}
              </option>
            ))}
          </select>
        </label>
        <Button type="submit" className="min-h-10" disabled={checkpoints.length < 2}>
          Show diff
        </Button>
      </form>
      <Alert message={diffError} />
      {diffLoading ? <p className="text-sm text-muted-foreground">Loading diff</p> : null}
      {diff ? <DiffView diff={diff} /> : null}
    </section>
  );
}
