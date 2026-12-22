import { Brain, ChevronRight, CircleDot, FilePen, Info, Layers, MessageSquare, TriangleAlert, Wrench } from "lucide-react";
import { memo, type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { brief, clip } from "../transcript/brief";
import { filterCounts, groupRows, isErrorState, TRANSCRIPT_FILTERS, type TranscriptFilter } from "../transcript/groups";
import type { TranscriptRow } from "../transcript/reduce";
import { Markdown } from "./Markdown";

const BOTTOM_THRESHOLD_PX = 24;
/** Frames to keep re-aiming at the end while off-screen rows settle to their real height. */
const SETTLE_FRAMES = 6;
const COLLAPSIBLE_KINDS = new Set(["assistant", "thinking", "tool", "notice"]);

function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(1)}s`;
  return `${Math.floor(seconds / 60)}m ${Math.round(seconds % 60)}s`;
}

/** Default expansion; a user toggle for the row id always wins over this. */
function defaultOpen(row: TranscriptRow): boolean {
  if (row.kind === "assistant") return true;
  if (row.kind === "tool") return row.state === "running" || row.state === "interrupted" || isErrorState(row.state);
  if (row.kind === "notice") return row.data?.level === "error";
  return false;
}

const stringify = (value: unknown) => (typeof value === "string" ? value : JSON.stringify(value, null, 2));

function KindIcon({ row }: { row: TranscriptRow }) {
  const props = { "aria-hidden": true, className: "size-4 shrink-0 text-muted-foreground" } as const;
  if (row.kind === "assistant") return <MessageSquare {...props} />;
  if (row.kind === "thinking") return <Brain {...props} />;
  if (row.kind === "tool") return <Wrench {...props} />;
  if (row.kind === "file") return <FilePen {...props} />;
  if (row.kind === "notice") return row.data?.level === "error" ? <TriangleAlert {...props} /> : <Info {...props} />;
  return <CircleDot {...props} />;
}

function TruncatedMarker() {
  return <p className="text-xs text-muted-foreground">truncated at 20k</p>;
}

function Block({ label, text }: { label: string; text: string }) {
  return (
    <div>
      <p className="text-xs font-medium text-muted-foreground">{label}</p>
      <pre className="font-mono text-xs whitespace-pre-wrap break-words">{text}</pre>
    </div>
  );
}

function rowLabel(row: TranscriptRow): { title: string; detail: string; meta: string } {
  if (row.kind === "assistant") return { title: "Assistant", detail: "", meta: "" };
  if (row.kind === "thinking") return { title: "Thinking", detail: "", meta: "" };
  if (row.kind === "tool") {
    const meta = [row.state, row.durationMs !== undefined ? formatDuration(row.durationMs) : ""].filter(Boolean).join(" · ");
    return { title: row.text, detail: brief(row.input), meta };
  }
  return { title: clip(row.text), detail: "", meta: typeof row.data?.level === "string" ? row.data.level : "" };
}

function rowBody(row: TranscriptRow, complete: boolean): ReactNode {
  if (row.kind === "assistant") return complete ? <Markdown text={row.text} /> : <pre className="font-mono text-sm whitespace-pre-wrap break-words">{row.text}</pre>;
  if (row.kind === "thinking") {
    return (
      <>
        <pre className="font-mono text-sm whitespace-pre-wrap break-words text-muted-foreground">{row.text}</pre>
        {row.truncated && <TruncatedMarker />}
      </>
    );
  }
  if (row.kind === "tool") {
    return (
      <>
        {row.input !== undefined && <Block label="Input" text={stringify(row.input)} />}
        {row.output !== undefined && <Block label="Output" text={row.output} />}
        {row.truncated && <TruncatedMarker />}
      </>
    );
  }
  return <pre className="font-mono text-xs whitespace-pre-wrap break-words">{row.text}</pre>;
}

type TranscriptRowItemProps = {
  row: TranscriptRow;
  open: boolean;
  complete: boolean;
  onToggle: (id: string, open: boolean) => void;
};

/** Memoized on the row object: the reducer keeps unchanged rows referentially stable. */
const TranscriptRowItem = memo(function TranscriptRowItem({ row, open, complete, onToggle }: TranscriptRowItemProps) {
  const itemClass = "transcript-row rounded-md bg-accent px-3 py-2 text-sm";
  if (!COLLAPSIBLE_KINDS.has(row.kind)) {
    return (
      <li data-attempt={row.attempt} data-entity={row.entity} className={itemClass}>
        <div className="flex items-start gap-2">
          <KindIcon row={row} />
          <span className="font-medium">{row.kind === "file" ? "File changed" : row.kind}</span>
          <span className="font-mono text-xs break-all">{row.text}</span>
        </div>
      </li>
    );
  }
  const { title, detail, meta } = rowLabel(row);
  return (
    <li data-attempt={row.attempt} data-entity={row.entity} className={itemClass}>
      <Collapsible open={open} onOpenChange={(next) => onToggle(row.id, next)}>
        <CollapsibleTrigger className="min-w-0 rounded-sm">
          <ChevronRight aria-hidden="true" className="transcript-chevron size-4 shrink-0 text-muted-foreground" />
          <KindIcon row={row} />
          <span className="min-w-0 truncate font-semibold">{title}</span>
          {detail && <span className="min-w-0 flex-1 truncate font-mono text-xs text-muted-foreground">{detail}</span>}
          {meta && <span className="ml-auto shrink-0 text-xs text-muted-foreground">{meta}</span>}
        </CollapsibleTrigger>
        <CollapsibleContent className="mt-2 flex flex-col gap-2">{rowBody(row, complete)}</CollapsibleContent>
      </Collapsible>
    </li>
  );
});

type ToolGroupItemProps = {
  id: string;
  rows: readonly TranscriptRow[];
  toggles: Readonly<Record<string, boolean>>;
  isComplete: (row: TranscriptRow) => boolean;
  onToggle: (id: string, open: boolean) => void;
};

/** A group stays open while any tool in it is running, interrupted, or failed, unless the reader toggled it. */
const groupDefaultOpen = (rows: readonly TranscriptRow[]) => rows.some((row) => defaultOpen(row));

function groupMeta(rows: readonly TranscriptRow[]): string {
  const running = rows.filter((row) => row.state === "running").length;
  const failed = rows.filter((row) => isErrorState(row.state)).length;
  const interrupted = rows.filter((row) => row.state === "interrupted").length;
  return [running && `${running} running`, failed && `${failed} failed`, interrupted && `${interrupted} interrupted`].filter(Boolean).join(" · ");
}

function groupNames(rows: readonly TranscriptRow[]): string {
  const names = [...new Set(rows.map((row) => row.text))];
  return names.length > 3 ? `${names.slice(0, 3).join(", ")} +${names.length - 3} more` : names.join(", ");
}

/** Consecutive tool calls of one turn, folded under one disclosure. */
function ToolGroupItem({ id, rows, toggles, isComplete, onToggle }: ToolGroupItemProps) {
  const open = toggles[id] ?? groupDefaultOpen(rows);
  const label = `${rows.length} tool calls`;
  const meta = groupMeta(rows);
  return (
    <li data-group={id} className="transcript-row rounded-md border border-border px-3 py-2 text-sm">
      <Collapsible open={open} onOpenChange={(next) => onToggle(id, next)}>
        <CollapsibleTrigger className="min-w-0 rounded-sm">
          <ChevronRight aria-hidden="true" className="transcript-chevron size-4 shrink-0 text-muted-foreground" />
          <Layers aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" />
          <span className="shrink-0 font-semibold">{label}</span>
          <span className="min-w-0 flex-1 truncate text-muted-foreground">{groupNames(rows)}</span>
          {meta && <span className="ml-auto shrink-0 text-xs font-medium">{meta}</span>}
        </CollapsibleTrigger>
        <CollapsibleContent className="mt-2">
          <ol aria-label={label} className="flex flex-col gap-2">
            {rows.map((row) => (
              <TranscriptRowItem key={row.id} row={row} open={toggles[row.id] ?? defaultOpen(row)} complete={isComplete(row)} onToggle={onToggle} />
            ))}
          </ol>
        </CollapsibleContent>
      </Collapsible>
    </li>
  );
}

/** The element that really scrolls the transcript: the nearest overflowing scroll container, else the nearest scroll container, else the page. */
export function scrollingElement(node: HTMLElement | null): HTMLElement | null {
  let candidate: HTMLElement | null = null;
  for (let el = node?.parentElement ?? null; el; el = el.parentElement) {
    const { overflowY } = getComputedStyle(el);
    if (overflowY === "auto" || overflowY === "scroll") {
      if (el.scrollHeight > el.clientHeight) return el;
      if (!candidate) candidate = el;
    }
  }
  return candidate ?? (document.scrollingElement as HTMLElement | null);
}

/**
 * How far the transcript's end lies below the visible bottom of its scroller.
 * The scroller's own end is no guide: the page is as tall as the longest pane beside the transcript.
 */
function overshoot(section: HTMLElement, scroller: HTMLElement): number {
  const visibleBottom = scroller === document.scrollingElement ? innerHeight : scroller.getBoundingClientRect().bottom;
  return section.getBoundingClientRect().bottom - visibleBottom;
}

function isHidden(section: HTMLElement): boolean {
  const { width, height } = section.getBoundingClientRect();
  return width === 0 && height === 0;
}

function scrollToEnd(section: HTMLElement | null) {
  const scroller = scrollingElement(section);
  if (section && scroller && !isHidden(section)) scroller.scrollTop += Math.max(0, overshoot(section, scroller));
}

export type TranscriptViewProps = {
  rows?: readonly TranscriptRow[];
  /** True once the job has finished and every event is loaded; unfinished assistant text is then complete. */
  terminal?: boolean;
  /** True when the job detail state is terminal; such a job opens at the top, a running one follows the end. */
  finished?: boolean;
};

/** Renders the reduced transcript as a collapsible timeline that follows the tail while the reader is at the bottom. */
export function TranscriptView({ rows = [], terminal = false, finished = false }: TranscriptViewProps) {
  const [toggles, setToggles] = useState<Readonly<Record<string, boolean>>>({});
  const [filter, setFilter] = useState<TranscriptFilter>("all");
  const [behind, setBehind] = useState(false);
  const sectionRef = useRef<HTMLElement>(null);
  const following = useRef(true);
  const seenRows = useRef(false);
  const lastTop = useRef(0);
  const settling = useRef(false);
  const stopFollow = useRef<() => void>(() => {});

  const onToggle = useCallback((id: string, open: boolean) => setToggles((prev) => ({ ...prev, [id]: open })), []);
  const counts = useMemo(() => filterCounts(rows), [rows]);
  const items = useMemo(() => groupRows(rows, filter), [rows, filter]);
  // Every group of the unfiltered view, so a group stays expanded or collapsed when the filter changes.
  const setAll = (open: boolean) =>
    setToggles((prev) => {
      const next = { ...prev };
      for (const row of rows) if (COLLAPSIBLE_KINDS.has(row.kind)) next[row.id] = open;
      for (const item of groupRows(rows)) if (item.type === "group") next[item.id] = open;
      return next;
    });
  const lastRow = rows[rows.length - 1];
  const isComplete = (row: TranscriptRow) => row.state === "completed" || terminal || row !== lastRow;

  useEffect(() => {
    // Scroll events do not bubble, so capture them at the document and ignore scrollers that do not contain the transcript.
    const onScroll = (event: Event) => {
      const section = sectionRef.current;
      if (!section || (event.target instanceof Element && !event.target.contains(section))) return;
      // A hidden (kept-mounted) tab has no box; its scroll events are not the reader's.
      if (isHidden(section)) return;
      const el = scrollingElement(section);
      if (!el) return;
      const decreased = el.scrollTop < lastTop.current;
      lastTop.current = el.scrollTop;
      if (overshoot(section, el) <= BOTTOM_THRESHOLD_PX) {
        following.current = true;
        setBehind(false);
      } else if (!settling.current || decreased) {
        // While settling, growth below the viewport is not the reader leaving the end.
        following.current = false;
      }
    };
    document.addEventListener("scroll", onScroll, { capture: true, passive: true });
    return () => document.removeEventListener("scroll", onScroll, { capture: true });
  }, []);

  /** Scrolls to the end now and re-aims for a few frames; any earlier loop is cancelled first so only one runs. */
  const followTail = () => {
    stopFollow.current();
    let left = SETTLE_FRAMES;
    let frame = 0;
    settling.current = true;
    scrollToEnd(sectionRef.current);
    const tick = () => {
      if (following.current) scrollToEnd(sectionRef.current);
      left -= 1;
      if (left > 0 && following.current) frame = requestAnimationFrame(tick);
      else settling.current = false;
    };
    frame = requestAnimationFrame(tick);
    stopFollow.current = () => {
      cancelAnimationFrame(frame);
      settling.current = false;
    };
  };

  // Reset a previously scrolled transcript container to the top when opening a finished job.
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs once per mounted transcript (keyed by job id)
  useLayoutEffect(() => {
    if (!finished) return;
    const scroller = scrollingElement(sectionRef.current);
    if (scroller && !scroller.hidden) scroller.scrollTop = 0;
  }, []);

  // `rows` changes on every append, so this runs once per batch; a job that is already finished opens at the top instead of the end.
  // biome-ignore lint/correctness/useExhaustiveDependencies: rows is the trigger, not a value read here
  useLayoutEffect(() => {
    if (rows.length === 0) return;
    if (!seenRows.current) {
      seenRows.current = true;
      if (finished) {
        following.current = false;
        return;
      }
    }
    if (!following.current) {
      // A finished job is read from the top, so more pages arriving are not news.
      if (!finished) setBehind(true);
      return;
    }
    followTail();
    return () => stopFollow.current();
  }, [rows]);

  const jump = () => {
    following.current = true;
    setBehind(false);
    followTail();
  };

  return (
    <section ref={sectionRef} aria-label="Output transcript" className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <fieldset className="m-0 flex min-w-0 flex-wrap items-center gap-1 border-0 p-0">
          <legend className="sr-only">Transcript filter</legend>
          {TRANSCRIPT_FILTERS.map(({ value, label }) => (
            <Button key={value} variant={filter === value ? "secondary" : "ghost"} size="sm" aria-pressed={filter === value} onClick={() => setFilter(value)}>
              {label} ({counts[value]})
            </Button>
          ))}
        </fieldset>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="ghost" size="sm" onClick={() => setAll(true)}>
            Expand all
          </Button>
          <Button variant="ghost" size="sm" onClick={() => setAll(false)}>
            Collapse all
          </Button>
        </div>
      </div>
      <p role="status" className="sr-only">
        {behind ? "New events below" : ""}
      </p>
      {behind && (
        <div data-slot="jump-to-latest" className="pointer-events-none absolute inset-x-0 bottom-4 z-10 flex justify-center">
          <Button size="sm" className="pointer-events-auto shadow-card" onClick={jump}>
            Jump to latest
          </Button>
        </div>
      )}
      {rows.length > 0 && items.length === 0 && <p className="text-sm">No events match this filter.</p>}
      <ol className="flex flex-col gap-2">
        {items.map((item) =>
          item.type === "group" ? (
            <ToolGroupItem key={item.id} id={item.id} rows={item.rows} toggles={toggles} isComplete={isComplete} onToggle={onToggle} />
          ) : (
            <TranscriptRowItem key={item.row.id} row={item.row} open={toggles[item.row.id] ?? defaultOpen(item.row)} complete={isComplete(item.row)} onToggle={onToggle} />
          ),
        )}
      </ol>
    </section>
  );
}
