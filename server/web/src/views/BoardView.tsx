import { Menu } from "@base-ui/react/menu";
import { ChevronRight } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { cn } from "@/lib/utils";
import type { CardDetailResponse, CardOptions, CardState, CardSummary, DashboardApiError } from "../api";
import { SplitView } from "../components/SplitView";
import { useBoardCards, useCardDetail } from "../hooks/queries";
import { useCardMove } from "../hooks/useCardMove";
import { useNarrowViewport } from "../hooks/useNarrowViewport";
import { type BoardLaneGrid, useBoardViewKeyboard } from "../keyboard";
import { BOARD_COLUMNS, COLUMN_LABELS, cardHref, diffCardMoves, formatMoveAnnouncement, formatRelativeTime, shortCardId, sortCards } from "../lib/board";
import { groupByProject } from "../lib/jobs";
import { CardDetail } from "./CardDetail";
import { CardDialog } from "./CardDialog";

export type BoardViewProps = {
  cards?: readonly CardSummary[];
  options?: CardOptions;
  loading?: boolean;
  error?: string | null;
  project?: string;
  truncated?: boolean;
  onProjectChange: (project: string) => void;
  onNavigate: (path: string, options?: { replace?: boolean }) => void;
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
const BOARD_FALLBACK_SCOPES = ["board"] as const;

function findCardLink(cardId: string | null): HTMLElement | null {
  if (!cardId) return null;
  return document.getElementById(`card-${cardId}`)?.querySelector<HTMLElement>("a[data-board-card]") ?? null;
}

/** The card being dragged; a drop counts only in its own lane and on a state the server allows. */
type Drag = { id: string; lane: string; from: CardState; targets: readonly CardState[] };

type BoardColumnsProps = {
  cardsByColumn: readonly (readonly CardSummary[])[];
  columns: readonly CardState[];
  laneKey?: string;
  project?: string;
  openCardId?: string | null;
  selectedCardId?: string | null;
  onSelectCard?: (cardId: string) => void;
  onNavigate: (path: string) => void;
  canDrag: boolean;
  drag: Drag | null;
  over: string | null;
  onDragChange: (drag: Drag | null) => void;
  onOverChange: (key: string | null) => void;
  onDropCard?: (cardId: string, state: CardState) => void;
};

function BoardColumns({
  cardsByColumn,
  columns,
  laneKey,
  project,
  openCardId,
  selectedCardId,
  onSelectCard,
  onNavigate,
  canDrag,
  drag,
  over,
  onDragChange,
  onOverChange,
  onDropCard,
}: BoardColumnsProps) {
  const lane = laneKey ?? "";
  const accepts = (column: CardState) => drag !== null && drag.lane === lane && drag.targets.includes(column);
  const endDrag = () => {
    onDragChange(null);
    onOverChange(null);
  };

  return (
    <>
      {columns.map((column, colIndex) => {
        const sorted = cardsByColumn[colIndex] ?? DEFAULT_CARDS;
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
              "flex w-64 shrink-0 flex-col rounded-lg bg-muted/60 p-3 outline-2 outline-offset-2 outline-transparent motion-safe:transition-[opacity,outline-color,background-color]",
              allowed && "outline-dashed outline-primary/40",
              over === dropKey && "bg-primary/10 outline-primary",
              blocked && "opacity-50",
            )}
          >
            <h2 id={headingId} className="flex items-center justify-between pb-2 text-sm font-semibold">
              <span>{COLUMN_LABELS[column]}</span>
              <span className="font-normal text-muted-foreground">{sorted.length}</span>
            </h2>
            <ol className="flex flex-1 flex-col gap-2 overflow-y-auto">
              {sorted.map((card) => {
                const href = cardHref(card.id, project);
                const targets = card.next_states ?? [];
                const draggable = canDrag && targets.length > 0;
                const isSelected = card.id === selectedCardId;
                const isOpen = card.id === openCardId;

                return (
                  <li key={card.id} id={`card-${card.id}`}>
                    <a
                      href={href}
                      data-board-card={card.id}
                      data-selected={isSelected ? "true" : undefined}
                      aria-current={isOpen ? "true" : undefined}
                      draggable={draggable}
                      onFocus={() => onSelectCard?.(card.id)}
                      onDragStart={(e) => {
                        if (!draggable) return;
                        e.dataTransfer.setData("text/plain", card.id);
                        e.dataTransfer.effectAllowed = "move";
                        onDragChange({ id: card.id, lane, from: card.state, targets });
                      }}
                      onDragEnd={endDrag}
                      onClick={(e) => {
                        e.preventDefault();
                        onSelectCard?.(card.id);
                        onNavigate(href);
                      }}
                      className={cn(
                        "flex flex-col gap-2 rounded-md border border-transparent bg-card p-3 shadow-card hover:bg-accent/50",
                        draggable && "cursor-grab active:cursor-grabbing",
                        isSelected && "border-primary bg-accent text-accent-foreground",
                        !isSelected && isOpen && "border-border bg-accent/50",
                        drag?.id === card.id && "opacity-50",
                      )}
                    >
                      <h3 className="line-clamp-2 text-sm font-medium tracking-tight text-foreground">{card.title}</h3>
                      <div className="flex flex-wrap items-center gap-2 text-[0.8125rem] text-muted-foreground">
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

  const isNarrow = useNarrowViewport();
  const [displayedCards, setDisplayedCards] = useState(cards);
  const [announcementText, setAnnouncementText] = useState(announcement);
  const [announcementSeq, setAnnouncementSeq] = useState(0);
  const [selectedCardId, setSelectedCardId] = useState<string | null>(cardId);
  const [moveMenuCardId, setMoveMenuCardId] = useState<string | null>(null);
  const [lastMovedCardId, setLastMovedCardId] = useState<string | null>(null);
  const prevAnnouncementRef = useRef(announcement);
  const snapshotRef = useRef(cards);
  const projectRef = useRef(project);
  const inFlightRef = useRef(false);
  const revisionRef = useRef(0);
  const boardRootRef = useRef<HTMLDivElement>(null);
  const detailRef = useRef<HTMLElement>(null);
  const scrollSelectedRef = useRef(false);
  const focusDetailOnOpenRef = useRef(false);
  const moveMenuReturnCardIdRef = useRef<string | null>(null);
  const moveMenuCloseReasonRef = useRef<string | null>(null);
  const pendingMoveFocusRef = useRef<{ cardId: string; fromState: CardState } | null>(null);
  const [showArchived, setShowArchived] = useState(false);
  const [drag, setDrag] = useState<Drag | null>(null);
  const [over, setOver] = useState<string | null>(null);

  const announce = useCallback((message: string) => {
    setAnnouncementText(message);
    setAnnouncementSeq((seq) => seq + 1);
  }, []);

  useEffect(() => {
    if (cardId) {
      setSelectedCardId(cardId);
      if (focusDetailOnOpenRef.current && !isNarrow) {
        focusDetailOnOpenRef.current = false;
        detailRef.current?.focus();
      }
    }
  }, [cardId, isNarrow]);

  useEffect(() => {
    if (!moveError) {
      setLastMovedCardId(null);
    } else {
      pendingMoveFocusRef.current = null;
    }
  }, [moveError]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: reset move-error owner when switching open card
  useEffect(() => {
    setLastMovedCardId(null);
  }, [cardId]);

  const handleMoveCard = useCallback(
    (targetCardId: string, state: CardState) => {
      if (!onMoveCard) return;
      setLastMovedCardId(targetCardId);
      onMoveCard(targetCardId, state);
    },
    [onMoveCard],
  );

  const dragProps = {
    canDrag: Boolean(onMoveCard) && !moveBusy,
    drag,
    over,
    onDragChange: setDrag,
    onOverChange: setOver,
    onDropCard: onMoveCard ? handleMoveCard : undefined,
  };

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

  const columns = useMemo(() => (showArchived ? BOARD_COLUMNS : BOARD_COLUMNS.filter((column) => column !== "archived")), [showArchived]);
  const visibleCards = useMemo(() => (showArchived ? displayedCards : displayedCards.filter((c) => c.state !== "archived")), [displayedCards, showArchived]);
  const visibleCardMap = useMemo(() => new Map(visibleCards.map((card) => [card.id, card])), [visibleCards]);

  const projectGroups = useMemo(
    () =>
      groupByProject(
        [...visibleCards].sort((a, b) => b.updated_at.localeCompare(a.updated_at)),
        (c) => c.project_root,
      ),
    [visibleCards],
  );

  const singleLaneColumns = useMemo(
    () =>
      columns.map((column) =>
        sortCards(
          visibleCards.filter((c) => c.state === column),
          column,
        ),
      ),
    [columns, visibleCards],
  );

  const swimlaneColumns = useMemo(
    () =>
      projectGroups.map((group) =>
        columns.map((column) =>
          sortCards(
            group.items.filter((c) => c.state === column),
            column,
          ),
        ),
      ),
    [projectGroups, columns],
  );

  const isSingleLane = Boolean(project || displayedCards.length === 0);

  const keyboardLanes = useMemo<readonly BoardLaneGrid[]>(
    () => (isSingleLane ? [singleLaneColumns.map((col) => col.map((c) => c.id))] : swimlaneColumns.map((lane) => lane.map((col) => col.map((c) => c.id)))),
    [isSingleLane, singleLaneColumns, swimlaneColumns],
  );

  const activeSelectedCardId = selectedCardId && visibleCardMap.has(selectedCardId) ? selectedCardId : cardId && visibleCardMap.has(cardId) ? cardId : null;

  useEffect(() => {
    if (!scrollSelectedRef.current || !activeSelectedCardId) return;
    scrollSelectedRef.current = false;
    const cardElement = document.getElementById(`card-${activeSelectedCardId}`);
    cardElement?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [activeSelectedCardId]);

  const nextStatesForCard = useCallback(
    (id: string | null): readonly CardState[] => {
      if (!id) return [];
      if (cardDetail?.card.id === id) return cardDetail.next_states;
      return visibleCardMap.get(id)?.next_states ?? [];
    },
    [cardDetail, visibleCardMap],
  );

  const moveMenuCard = moveMenuCardId ? (visibleCardMap.get(moveMenuCardId) ?? null) : null;
  const moveMenuStates = useMemo(() => (moveMenuCard ? nextStatesForCard(moveMenuCard.id) : []), [moveMenuCard, nextStatesForCard]);

  useEffect(() => {
    if (moveMenuCardId && (!moveMenuCard || moveMenuStates.length === 0)) {
      setMoveMenuCardId(null);
    }
  }, [moveMenuCardId, moveMenuCard, moveMenuStates.length]);

  useEffect(() => {
    const pending = pendingMoveFocusRef.current;
    if (!pending) return;
    const displayed = displayedCards.find((card) => card.id === pending.cardId);
    if (!displayed) {
      pendingMoveFocusRef.current = null;
      return;
    }
    if (displayed.state === pending.fromState) return;
    pendingMoveFocusRef.current = null;
    if (!visibleCardMap.has(pending.cardId)) return;
    const link = findCardLink(pending.cardId);
    link?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    link?.focus();
  }, [displayedCards, visibleCardMap]);

  const selectCard = useCallback((id: string) => {
    if (pendingMoveFocusRef.current && pendingMoveFocusRef.current.cardId !== id) {
      pendingMoveFocusRef.current = null;
    }
    setSelectedCardId(id);
  }, []);

  const selectCardByKey = useCallback(
    (id: string) => {
      scrollSelectedRef.current = true;
      selectCard(id);
      const card = visibleCardMap.get(id);
      if (card) {
        announce(`Selected ${card.title}, ${COLUMN_LABELS[card.state] ?? card.state}`);
      }
    },
    [selectCard, visibleCardMap, announce],
  );

  const openCardByClick = useCallback(
    (cardHref: string) => {
      focusDetailOnOpenRef.current = false;
      onNavigate(cardHref);
    },
    [onNavigate],
  );

  const openCardByKey = useCallback(
    (id: string) => {
      const targetHref = cardHref(id, project);
      if (id === cardId) {
        if (!isNarrow) detailRef.current?.focus();
        return;
      }
      focusDetailOnOpenRef.current = !isNarrow;
      onNavigate(targetHref);
    },
    [project, cardId, isNarrow, onNavigate],
  );

  useBoardViewKeyboard({
    lanes: keyboardLanes,
    selectedCardId: activeSelectedCardId,
    canMoveSelected: () => {
      if (!onMoveCard) return { ok: false, reason: "Card moves are unavailable" };
      if (moveBusy) return { ok: false, reason: "Move in progress" };
      if (nextStatesForCard(activeSelectedCardId).length === 0) return { ok: false, reason: "No moves allowed for this card" };
      return { ok: true };
    },
    announce,
    onSelectCard: selectCardByKey,
    onOpenCard: openCardByKey,
    onOpenMoveMenu: (id) => {
      moveMenuCloseReasonRef.current = null;
      moveMenuReturnCardIdRef.current = id;
      pendingMoveFocusRef.current = null;
      setMoveMenuCardId(id);
    },
    fallbackScopes: BOARD_FALLBACK_SCOPES,
  });

  const moveMenuAnchor = moveMenuCard ? (document.getElementById(`card-${moveMenuCard.id}`) ?? boardRootRef.current) : null;
  const showDetailMoveError = Boolean(moveError && cardId && (lastMovedCardId === null || lastMovedCardId === cardId));
  const showBoardMoveError = Boolean(moveError && !showDetailMoveError);

  const boardList = (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-hidden p-4">
      {error && (
        <div className="callout callout-error" role="alert">
          {error}
        </div>
      )}

      {showBoardMoveError && moveError && (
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

      <div className="flex min-h-0 flex-1 gap-4 overflow-hidden">
        {isSingleLane ? (
          <div className="flex flex-1 gap-4 overflow-x-auto pb-4">
            <BoardColumns
              cardsByColumn={singleLaneColumns}
              columns={columns}
              project={project}
              openCardId={cardId}
              selectedCardId={activeSelectedCardId}
              onSelectCard={selectCard}
              onNavigate={openCardByClick}
              {...dragProps}
            />
          </div>
        ) : (
          <div className="flex flex-1 flex-col gap-6 overflow-y-auto">
            {projectGroups.map((group, index) => {
              const laneKey = `lane-${index}`;
              return (
                <details key={group.root || "no-project"} open className="group space-y-2">
                  <summary className="flex cursor-pointer list-none select-none items-center gap-2 px-1 py-1 text-sm font-semibold text-foreground [&::-webkit-details-marker]:hidden">
                    <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-muted-foreground transition-transform group-open:rotate-90" />
                    <span>{group.name}</span>
                    {group.root ? (
                      <span title={group.root} className="truncate text-[0.8125rem] font-normal text-muted-foreground">
                        {group.root}
                      </span>
                    ) : null}
                    <span className="ml-auto text-[0.8125rem] font-normal text-muted-foreground">
                      {group.items.length}
                      <span className="sr-only">{group.items.length === 1 ? " card" : " cards"}</span>
                    </span>
                  </summary>
                  <div className="flex gap-4 overflow-x-auto pb-4">
                    <BoardColumns
                      cardsByColumn={swimlaneColumns[index] ?? []}
                      columns={columns}
                      laneKey={laneKey}
                      openCardId={cardId}
                      selectedCardId={activeSelectedCardId}
                      onSelectCard={selectCard}
                      onNavigate={openCardByClick}
                      {...dragProps}
                    />
                  </div>
                </details>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );

  const detailMove = onMoveCard && cardId ? (state: CardState) => handleMoveCard(cardId, state) : undefined;
  const detailClose = cardId ? () => onNavigate(closeHref) : undefined;

  return (
    <div ref={boardRootRef} className="board-view flex min-h-0 flex-1 flex-col overflow-hidden">
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only" aria-label="Announcements">
        <span key={announcementSeq}>{announcementText}</span>
      </div>

      <div className="flex shrink-0 flex-wrap items-center justify-between gap-4 border-b border-divider bg-card px-4 py-2">
        <div className="flex items-center gap-2">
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
          {truncated && <p className="text-[0.8125rem] text-muted-foreground">Older DONE, CANCELLED, and ARCHIVED cards are hidden.</p>}
          <Button type="button" variant={showArchived ? "secondary" : "ghost"} size="sm" aria-pressed={showArchived} onClick={() => setShowArchived((show) => !show)}>
            Show archived
          </Button>
        </div>
      </div>

      <SplitView
        hasDetail={false}
        listLabel="Board columns"
        resizeLabel="Resize board and card detail"
        defaultListSize={68}
        minListSize={40}
        minDetailSize={24}
        list={boardList}
        detail={
          <CardDetail
            detail={cardId ? cardDetail : null}
            loading={cardId ? cardLoading : false}
            error={cardId ? cardError : null}
            onClose={detailClose}
            onMove={detailMove}
            moveBusy={moveBusy}
            moveError={showDetailMoveError ? moveError : null}
            onNavigate={onNavigate}
            empty={!cardId}
            landmark
            detailRef={detailRef}
          />
        }
      />

      <CardDialog
        open={isNarrow && Boolean(cardId)}
        detail={cardDetail}
        loading={cardLoading}
        error={cardError}
        onClose={() => onNavigate(closeHref)}
        onMove={detailMove}
        moveBusy={moveBusy}
        moveError={showDetailMoveError ? moveError : null}
        onNavigate={onNavigate}
        announcementText={announcementText}
        announcementSeq={announcementSeq}
      />

      <Menu.Root
        open={Boolean(moveMenuCard && moveMenuStates.length > 0)}
        onOpenChange={(nextOpen, details) => {
          if (!nextOpen) {
            moveMenuCloseReasonRef.current = details.reason;
            setMoveMenuCardId(null);
          }
        }}
        onOpenChangeComplete={(nextOpen) => {
          if (!nextOpen && moveMenuCloseReasonRef.current !== "outside-press") {
            const target = findCardLink(moveMenuReturnCardIdRef.current);
            if (target && document.activeElement !== target) {
              target.focus();
            }
          }
        }}
      >
        <Menu.Portal>
          <Menu.Positioner anchor={moveMenuAnchor} side="bottom" align="start" sideOffset={6} className="z-50 outline-none">
            <Menu.Popup
              aria-label="Move card"
              finalFocus={() => {
                if (moveMenuCloseReasonRef.current === "outside-press") return false;
                return findCardLink(moveMenuReturnCardIdRef.current) ?? false;
              }}
              className="flex min-w-44 flex-col rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-popover outline-none"
            >
              <div className="px-2 py-1 text-[0.8125rem] font-semibold text-muted-foreground">Move to</div>
              {moveMenuStates.map((state) => (
                <Menu.Item
                  key={state}
                  disabled={moveBusy}
                  onClick={() => {
                    if (!moveMenuCard) return;
                    pendingMoveFocusRef.current = { cardId: moveMenuCard.id, fromState: moveMenuCard.state };
                    handleMoveCard(moveMenuCard.id, state);
                  }}
                  className="flex cursor-default items-center rounded-sm px-2.5 py-1.5 text-sm text-popover-foreground outline-none select-none data-highlighted:bg-primary data-highlighted:text-primary-foreground data-disabled:pointer-events-none data-disabled:opacity-50"
                >
                  {COLUMN_LABELS[state]}
                </Menu.Item>
              ))}
            </Menu.Popup>
          </Menu.Positioner>
        </Menu.Portal>
      </Menu.Root>
    </div>
  );
}

export type BoardPageProps = {
  project: string;
  cardId: string | null;
  onProjectChange: (project: string) => void;
  onNavigate: (path: string, options?: { replace?: boolean }) => void;
};

const messageOf = (error: unknown) => (error instanceof Error ? error.message : null);

export function BoardPage({ project, cardId, onProjectChange, onNavigate }: BoardPageProps) {
  const [announcement, setAnnouncement] = useState("");

  const clearCardSelection = useCallback(() => {
    const url = new URL(location.href);
    url.searchParams.delete("card");
    onNavigate(url.pathname + url.search, { replace: true });
    setAnnouncement("Card not found");
  }, [onNavigate]);

  const navigateFromBoard = useCallback(
    (path: string, options?: { replace?: boolean }) => {
      setAnnouncement("");
      if (options) onNavigate(path, options);
      else onNavigate(path);
    },
    [onNavigate],
  );

  useEffect(() => {
    const onPopState = () => setAnnouncement("");
    addEventListener("popstate", onPopState);
    return () => removeEventListener("popstate", onPopState);
  }, []);

  const boardQuery = useBoardCards(project, { enabled: true });
  const cardQuery = useCardDetail(cardId, { onNotFound: clearCardSelection });
  const cardMove = useCardMove(cardId);

  const cardDetail = cardQuery.data?.card.id === cardId ? cardQuery.data : null;
  const cardError = cardQuery.error instanceof Error ? { status: (cardQuery.error as DashboardApiError).status, message: cardQuery.error.message } : null;

  return (
    <BoardView
      cards={boardQuery.data?.cards ?? DEFAULT_CARDS}
      options={boardQuery.data?.options ?? { projects: [] }}
      loading={boardQuery.isLoading}
      error={boardQuery.error ? (messageOf(boardQuery.error) ?? "Unable to load board.") : null}
      project={project}
      truncated={boardQuery.data?.truncated ?? false}
      onProjectChange={onProjectChange}
      onNavigate={navigateFromBoard}
      cardId={cardId}
      cardDetail={cardDetail}
      cardLoading={cardQuery.isLoading}
      cardError={cardError}
      onMoveCard={cardMove.move}
      moveBusy={cardMove.busy}
      moveError={cardMove.error}
      announcement={announcement}
    />
  );
}
