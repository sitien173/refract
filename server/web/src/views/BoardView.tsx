import { ChevronRight } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { cn } from "@/lib/utils";
import type { CardDetailResponse, CardOptions, CardState, CardSummary } from "../api";
import { ViewNav } from "../components/ViewNav";
import { BOARD_COLUMNS, COLUMN_LABELS, diffCardMoves, formatMoveAnnouncement, formatRelativeTime, shortCardId, sortCards } from "../lib/board";
import { groupByProject } from "../lib/jobs";
import { CardDialog } from "./CardDialog";

export type BoardViewProps = {
  cards?: readonly CardSummary[];
  options?: CardOptions;
  loading?: boolean;
  error?: string | null;
  project?: string;
  truncated?: boolean;
  onProjectChange: (project: string) => void;
  onNavigate: (path: string) => void;
  cardId?: string | null;
  cardDetail?: CardDetailResponse | null;
  cardLoading?: boolean;
  cardError?: { status?: number; message?: string } | string | null;
  onMoveCard?: (cardId: string, state: CardState) => void;
  moveBusy?: boolean;
  moveError?: string | null;
  announcement?: string;
};

const FIELD_LABEL = "text-[0.8125rem] font-medium text-muted-foreground";
const DEFAULT_CARDS: readonly CardSummary[] = [];

/** The card being dragged; a drop counts only in its own lane and on a state the server allows. */
type Drag = { id: string; lane: string; from: CardState; targets: readonly CardState[] };

type BoardColumnsProps = {
  cards: readonly CardSummary[];
  columns: readonly CardState[];
  laneKey?: string;
  project?: string;
  onNavigate: (path: string) => void;
  canDrag: boolean;
  drag: Drag | null;
  over: string | null;
  onDragChange: (drag: Drag | null) => void;
  onOverChange: (key: string | null) => void;
  onDropCard?: (cardId: string, state: CardState) => void;
};

function BoardColumns({ cards, columns, laneKey, project, onNavigate, canDrag, drag, over, onDragChange, onOverChange, onDropCard }: BoardColumnsProps) {
  const lane = laneKey ?? "";
  const accepts = (column: CardState) => drag !== null && drag.lane === lane && drag.targets.includes(column);
  const endDrag = () => {
    onDragChange(null);
    onOverChange(null);
  };

  return (
    <>
      {columns.map((column) => {
        const columnCards = cards.filter((c) => c.state === column);
        const sorted = sortCards(columnCards, column);
        const headingId = laneKey ? `column-${laneKey}-${column}-heading` : `column-${column}-heading`;
        const dropKey = `${lane}:${column}`;
        const allowed = accepts(column);
        const blocked = drag !== null && !allowed && !(drag.lane === lane && drag.from === column);

        return (
          <section
            key={column}
            aria-labelledby={headingId}
            data-drop-target={drag === null ? undefined : allowed ? "allowed" : "blocked"}
            onDragOver={(e) => {
              if (!allowed) return;
              e.preventDefault();
              e.dataTransfer.dropEffect = "move";
              if (over !== dropKey) onOverChange(dropKey);
            }}
            onDragLeave={(e) => {
              if (over === dropKey && !e.currentTarget.contains(e.relatedTarget as Node | null)) onOverChange(null);
            }}
            onDrop={(e) => {
              if (!allowed || drag === null) return;
              e.preventDefault();
              onDropCard?.(drag.id, column);
              endDrag();
            }}
            className={cn(
              "flex w-72 shrink-0 flex-col rounded-lg bg-muted/40 p-3 outline-2 outline-offset-2 outline-transparent motion-safe:transition-[opacity,outline-color,background-color]",
              allowed && "outline-dashed outline-primary/40",
              over === dropKey && "bg-primary/10 outline-primary",
              blocked && "opacity-50",
            )}
          >
            <h2 id={headingId} className="flex items-center justify-between pb-2 text-sm font-semibold">
              <span>{COLUMN_LABELS[column]}</span>
              <span className="text-muted-foreground font-normal">{sorted.length}</span>
            </h2>
            <ol className="flex flex-1 flex-col gap-2 overflow-y-auto">
              {sorted.map((card) => {
                const cardHref = project
                  ? `/dashboard/board?project=${encodeURIComponent(project)}&card=${encodeURIComponent(card.id)}`
                  : `/dashboard/board?card=${encodeURIComponent(card.id)}`;

                const targets = card.next_states ?? [];
                const draggable = canDrag && targets.length > 0;

                return (
                  <li key={card.id} id={`card-${card.id}`}>
                    <a
                      href={cardHref}
                      draggable={draggable}
                      onDragStart={(e) => {
                        if (!draggable) return;
                        e.dataTransfer.setData("text/plain", card.id);
                        e.dataTransfer.effectAllowed = "move";
                        onDragChange({ id: card.id, lane, from: card.state, targets });
                      }}
                      onDragEnd={endDrag}
                      onClick={(e) => {
                        e.preventDefault();
                        onNavigate(cardHref);
                      }}
                      className={cn(
                        "block flex flex-col gap-2 rounded-md bg-card p-3 shadow-card transition-shadow hover:shadow-md",
                        draggable && "cursor-grab active:cursor-grabbing",
                        drag?.id === card.id && "opacity-50",
                      )}
                    >
                      <h3 className="line-clamp-2 text-sm font-medium tracking-tight text-foreground">{card.title}</h3>
                      <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                        <span>{shortCardId(card.id)}</span>
                        <span>•</span>
                        <span>{formatRelativeTime(card.updated_at)}</span>
                        <span>•</span>
                        <span>
                          {card.job_ids.length} {card.job_ids.length === 1 ? "job" : "jobs"}
                        </span>
                      </div>
                    </a>
                  </li>
                );
              })}
            </ol>
          </section>
        );
      })}
    </>
  );
}

export function BoardView({
  cards = DEFAULT_CARDS,
  options = { projects: [] },
  loading = false,
  error = null,
  project = "",
  truncated = false,
  onProjectChange,
  onNavigate,
  cardId = null,
  cardDetail = null,
  cardLoading = false,
  cardError = null,
  onMoveCard,
  moveBusy = false,
  moveError = null,
  announcement = "",
}: BoardViewProps) {
  const projectChoices = [{ value: null, label: "All projects" }, ...(options.projects ?? []).map((p) => ({ value: p.id, label: p.root }))];
  const closeHref = project ? `/dashboard/board?project=${encodeURIComponent(project)}` : "/dashboard/board";

  const [displayedCards, setDisplayedCards] = useState(cards);
  const [announcementText, setAnnouncementText] = useState(announcement);
  const [announcementSeq, setAnnouncementSeq] = useState(0);
  const prevAnnouncementRef = useRef(announcement);
  const snapshotRef = useRef(cards);
  const projectRef = useRef(project);
  const inFlightRef = useRef(false);
  const revisionRef = useRef(0);
  const [showArchived, setShowArchived] = useState(false);
  const [drag, setDrag] = useState<Drag | null>(null);
  const [over, setOver] = useState<string | null>(null);
  const dragProps = { canDrag: Boolean(onMoveCard) && !moveBusy, drag, over, onDragChange: setDrag, onOverChange: setOver, onDropCard: onMoveCard };

  useEffect(() => {
    if (announcement !== prevAnnouncementRef.current) {
      prevAnnouncementRef.current = announcement;
      setAnnouncementText(announcement);
      setAnnouncementSeq((seq) => seq + 1);
    }
  }, [announcement]);

  useEffect(() => {
    if (project !== projectRef.current) {
      projectRef.current = project;
      revisionRef.current += 1;
      snapshotRef.current = cards;
      setDisplayedCards(cards);
      setAnnouncementText("");
      setAnnouncementSeq((seq) => seq + 1);
      return;
    }

    revisionRef.current += 1;

    const moves = diffCardMoves(snapshotRef.current, cards);
    if (moves.length > 0) {
      setAnnouncementText(formatMoveAnnouncement(moves));
      setAnnouncementSeq((seq) => seq + 1);
    }

    const noMoves = moves.length === 0;
    const isHidden = typeof document !== "undefined" && Boolean(document.hidden);
    const reducedMotion = typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
    const noTransitionApi = typeof document?.startViewTransition !== "function";
    const isInFlight = inFlightRef.current;

    if (noMoves || isHidden || reducedMotion || noTransitionApi || isInFlight) {
      snapshotRef.current = cards;
      setDisplayedCards(cards);
      return;
    }

    const movingCardIds = moves.map((m) => m.card.id);
    const capturedRevision = revisionRef.current;

    queueMicrotask(() => {
      if (revisionRef.current !== capturedRevision) {
        return;
      }
      if (inFlightRef.current) {
        revisionRef.current += 1;
        snapshotRef.current = cards;
        setDisplayedCards(cards);
        return;
      }
      inFlightRef.current = true;

      for (const id of movingCardIds) {
        const el = document.getElementById(`card-${id}`);
        el?.style.setProperty("view-transition-name", `card-${id}`);
      }

      try {
        const transition = document.startViewTransition(() => {
          if (revisionRef.current !== capturedRevision) {
            return;
          }
          flushSync(() => {
            snapshotRef.current = cards;
            setDisplayedCards(cards);
          });
          for (const id of movingCardIds) {
            const el = document.getElementById(`card-${id}`);
            el?.style.setProperty("view-transition-name", `card-${id}`);
          }
        });

        transition.finished.finally(() => {
          inFlightRef.current = false;
          for (const id of movingCardIds) {
            const el = document.getElementById(`card-${id}`);
            el?.style.removeProperty("view-transition-name");
          }
        });
      } catch {
        inFlightRef.current = false;
        if (revisionRef.current === capturedRevision) {
          snapshotRef.current = cards;
          setDisplayedCards(cards);
        }
        for (const id of movingCardIds) {
          const el = document.getElementById(`card-${id}`);
          el?.style.removeProperty("view-transition-name");
        }
      }
    });
  }, [cards, project]);

  const columns = showArchived ? BOARD_COLUMNS : BOARD_COLUMNS.filter((column) => column !== "archived");
  const visibleCards = useMemo(() => (showArchived ? displayedCards : displayedCards.filter((c) => c.state !== "archived")), [displayedCards, showArchived]);

  const projectGroups = useMemo(
    () =>
      groupByProject(
        [...visibleCards].sort((a, b) => b.updated_at.localeCompare(a.updated_at)),
        (c) => c.project_root,
      ),
    [visibleCards],
  );

  return (
    <main className="board-view mx-auto flex min-h-screen max-w-[1600px] flex-col gap-4 p-6">
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only" aria-label="Announcements">
        <span key={announcementSeq}>{announcementText}</span>
      </div>

      <header className="flex items-center justify-between">
        <h1 className="text-2xl font-semibold tracking-tight">Board</h1>
        <ViewNav current="board" onNavigate={onNavigate} />
      </header>

      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex flex-col gap-1">
          <span className={FIELD_LABEL}>Project</span>
          <Select items={projectChoices} value={project || null} onValueChange={(val) => onProjectChange(val ?? "")}>
            <SelectTrigger aria-label="Filter by project">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {projectChoices.map((item) => (
                <SelectItem key={item.value === null ? "none" : `value:${item.value}`} value={item.value}>
                  {item.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        <div className="flex items-center gap-4">
          {truncated && <p className="text-xs text-muted-foreground">Older DONE, CANCELLED, and ARCHIVED cards are hidden.</p>}
          <Button type="button" variant={showArchived ? "secondary" : "ghost"} size="sm" aria-pressed={showArchived} onClick={() => setShowArchived((show) => !show)}>
            Show archived
          </Button>
        </div>
      </div>

      {error && (
        <div className="callout callout-error" role="alert">
          {error}
        </div>
      )}

      {moveError && !cardId && (
        <div className="callout callout-error" role="alert">
          {moveError}
        </div>
      )}

      {loading && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading board…
        </p>
      )}

      {displayedCards.length === 0 && !loading && <p className="text-sm text-muted-foreground">No cards yet. The Coordinator creates cards through MCP.</p>}

      <div className="flex flex-1 gap-4 overflow-hidden">
        {project || displayedCards.length === 0 ? (
          <div className="flex flex-1 gap-4 overflow-x-auto pb-4">
            <BoardColumns cards={visibleCards} columns={columns} project={project} onNavigate={onNavigate} {...dragProps} />
          </div>
        ) : (
          <div className="flex flex-1 flex-col gap-6 overflow-y-auto">
            {projectGroups.map((group, index) => {
              const laneKey = `lane-${index}`;
              return (
                <details key={group.root || "no-project"} open className="group space-y-2">
                  <summary className="flex cursor-pointer select-none items-center gap-2 list-none px-1 py-1 text-sm font-semibold text-foreground [&::-webkit-details-marker]:hidden">
                    <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-muted-foreground transition-transform group-open:rotate-90" />
                    <span>{group.name}</span>
                    {group.root ? (
                      <span title={group.root} className="truncate font-normal text-muted-foreground text-xs">
                        {group.root}
                      </span>
                    ) : null}
                    <span className="ml-auto font-normal text-muted-foreground text-xs">
                      {group.items.length}
                      <span className="sr-only">{group.items.length === 1 ? " card" : " cards"}</span>
                    </span>
                  </summary>
                  <div className="flex gap-4 overflow-x-auto pb-4">
                    <BoardColumns cards={group.items} columns={columns} laneKey={laneKey} onNavigate={onNavigate} {...dragProps} />
                  </div>
                </details>
              );
            })}
          </div>
        )}
        <CardDialog
          open={Boolean(cardId)}
          detail={cardDetail}
          loading={cardLoading}
          error={cardError}
          onClose={() => onNavigate(closeHref)}
          onMove={onMoveCard && cardId ? (state) => onMoveCard(cardId, state) : undefined}
          moveBusy={moveBusy}
          moveError={moveError}
          announcementText={announcementText}
          announcementSeq={announcementSeq}
        />
      </div>
    </main>
  );
}
