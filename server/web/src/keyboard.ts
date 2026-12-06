import { createContext, createElement, type ReactNode, useContext, useEffect, useRef } from "react";
import { isTerminalJobState } from "./api";
import type { DashboardTab, DashboardView } from "./router";

export const SEQUENCE_TIMEOUT_MS = 1000;

export type KeyScope = "global" | "list" | "jobs" | "detail" | "board";

export type KeyBindingId =
  | "palette.open"
  | "help.open"
  | "nav.live"
  | "nav.jobs"
  | "nav.board"
  | "escape"
  | "list.next"
  | "list.prev"
  | "list.focusDetail"
  | "jobs.search"
  | "detail.tab.transcript"
  | "detail.tab.prompt"
  | "detail.tab.result"
  | "detail.tab.metadata"
  | "detail.cancel"
  | "detail.retry"
  | "detail.answer"
  | "board.prevColumn"
  | "board.nextColumn"
  | "board.nextCard"
  | "board.prevCard"
  | "board.open"
  | "board.move";

export type KeyBinding = {
  id: KeyBindingId;
  scope: KeyScope;
  keys: readonly string[];
  mod?: boolean;
  keyLabel: string;
  description: string;
};

/** Return `false` to decline handling an event and leave `defaultPrevented` unchanged. */
export type KeyHandler = ((event: KeyboardEvent) => boolean | undefined) | ((event: KeyboardEvent) => void);

export type KeyHandlers = Partial<Record<KeyBindingId, KeyHandler>>;

export const SCOPE_ORDER: readonly KeyScope[] = ["global", "list", "jobs", "detail", "board"];

export const SCOPE_LABELS: Record<KeyScope, string> = {
  global: "Everywhere",
  list: "Live and Jobs list",
  jobs: "Jobs list",
  detail: "Job detail",
  board: "Board",
};

export const BINDING_TABLES: Record<KeyScope, readonly KeyBinding[]> = {
  global: [
    { id: "palette.open", scope: "global", keys: ["k"], mod: true, keyLabel: "Ctrl+K / Cmd+K", description: "Open the command palette" },
    { id: "help.open", scope: "global", keys: ["?"], keyLabel: "?", description: "Open the key help overlay" },
    { id: "nav.live", scope: "global", keys: ["g", "l"], keyLabel: "g l", description: "Go to Live" },
    { id: "nav.jobs", scope: "global", keys: ["g", "j"], keyLabel: "g j", description: "Go to Jobs" },
    { id: "nav.board", scope: "global", keys: ["g", "b"], keyLabel: "g b", description: "Go to Board" },
    { id: "escape", scope: "global", keys: ["Escape"], keyLabel: "Esc", description: "Close the top dialog. At less than 1100 px, return from the detail to the list." },
  ],
  list: [
    { id: "list.next", scope: "list", keys: ["j"], keyLabel: "j", description: "Select the next row" },
    { id: "list.prev", scope: "list", keys: ["k"], keyLabel: "k", description: "Select the previous row" },
    { id: "list.focusDetail", scope: "list", keys: ["Enter"], keyLabel: "Enter", description: "Move focus into the detail pane" },
  ],
  jobs: [{ id: "jobs.search", scope: "jobs", keys: ["/"], keyLabel: "/", description: "Focus the job ID search field" }],
  detail: [
    { id: "detail.tab.transcript", scope: "detail", keys: ["1"], keyLabel: "1", description: "Show Transcript" },
    { id: "detail.tab.prompt", scope: "detail", keys: ["2"], keyLabel: "2", description: "Show Prompt" },
    { id: "detail.tab.result", scope: "detail", keys: ["3"], keyLabel: "3", description: "Show Result" },
    { id: "detail.tab.metadata", scope: "detail", keys: ["4"], keyLabel: "4", description: "Show Metadata" },
    { id: "detail.cancel", scope: "detail", keys: ["c"], keyLabel: "c", description: "Cancel the job, after a confirmation dialog" },
    { id: "detail.retry", scope: "detail", keys: ["r"], keyLabel: "r", description: "Retry the job" },
    { id: "detail.answer", scope: "detail", keys: ["a"], keyLabel: "a", description: "Open the answer form for a pending question" },
  ],
  board: [
    { id: "board.prevColumn", scope: "board", keys: ["h"], keyLabel: "h", description: "Select a card in the previous column" },
    { id: "board.nextColumn", scope: "board", keys: ["l"], keyLabel: "l", description: "Select a card in the next column" },
    { id: "board.nextCard", scope: "board", keys: ["j"], keyLabel: "j", description: "Select a card below" },
    { id: "board.prevCard", scope: "board", keys: ["k"], keyLabel: "k", description: "Select a card above" },
    { id: "board.open", scope: "board", keys: ["Enter"], keyLabel: "Enter", description: "Open the selected card" },
    { id: "board.move", scope: "board", keys: ["m"], keyLabel: "m", description: "Open the move menu of the selected card" },
  ],
};

export const ALL_BINDINGS: readonly KeyBinding[] = SCOPE_ORDER.flatMap((scope) => BINDING_TABLES[scope]);

const BINDING_BY_ID = new Map<KeyBindingId, KeyBinding>(ALL_BINDINGS.map((binding) => [binding.id, binding]));

const REPEATABLE_BINDINGS: ReadonlySet<KeyBindingId> = new Set(["list.next", "list.prev", "board.prevColumn", "board.nextColumn", "board.nextCard", "board.prevCard"]);

const MODIFIER_KEYS: ReadonlySet<string> = new Set(["Shift", "Control", "Alt", "Meta"]);

export function getBinding(id: KeyBindingId): KeyBinding | undefined {
  return BINDING_BY_ID.get(id);
}

export function scopesForView(view: DashboardView, options?: { hasDetail?: boolean }): readonly KeyScope[] {
  if (view === "board") return ["board", "global"];
  const includeDetail = options?.hasDetail ?? true;
  if (view === "live") return includeDetail ? ["detail", "list", "global"] : ["list", "global"];
  return includeDetail ? ["detail", "jobs", "list", "global"] : ["jobs", "list", "global"];
}

const INACTIVE_DIALOG_SELECTOR =
  '[role="dialog"][data-closed], [role="dialog"][data-ending-style], [role="dialog"][hidden], [role="alertdialog"][data-closed], [role="alertdialog"][data-ending-style], [role="alertdialog"][hidden]';

export function isEditableElement(node: EventTarget | null): boolean {
  if (!(node instanceof Element)) return false;
  if (node.closest(INACTIVE_DIALOG_SELECTOR)) return false;
  const tag = node.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  if (node instanceof HTMLElement && node.isContentEditable) return true;
  const editable = node.closest("[contenteditable]");
  if (editable) {
    const value = editable.getAttribute("contenteditable");
    if (value === "" || value === "true" || value === "plaintext-only") return true;
  }
  const role = node.getAttribute("role");
  if (role === "textbox" || role === "searchbox") return true;
  if (node.closest('[role="listbox"]')) return true;
  return false;
}

export function hasOpenDialog(doc: Document = document): boolean {
  for (const el of doc.querySelectorAll('[role="dialog"], [role="alertdialog"]')) {
    if (el.hasAttribute("hidden") || el.hasAttribute("data-closed") || el.hasAttribute("data-ending-style")) continue;
    return true;
  }
  return false;
}

export function hasOpenMenu(doc: Document = document): boolean {
  for (const el of doc.querySelectorAll('[role="menu"]')) {
    if (el.hasAttribute("hidden") || el.hasAttribute("data-closed") || el.hasAttribute("data-ending-style")) continue;
    return true;
  }
  return false;
}

export type KeyboardControllerOptions = {
  getScopes: () => readonly KeyScope[];
  getHandler: (id: KeyBindingId) => KeyHandler | undefined;
  isDialogOpen?: () => boolean;
  target?: Document;
};

function activeBindings(scopes: readonly KeyScope[]): KeyBinding[] {
  const result: KeyBinding[] = [];
  for (const scope of scopes) {
    result.push(...BINDING_TABLES[scope]);
  }
  return result;
}

export function createKeyboardController(options: KeyboardControllerOptions): { dispose: () => void } {
  const doc = options.target ?? document;
  let pendingPrefix: string | null = null;
  let pendingTimer: ReturnType<typeof setTimeout> | null = null;

  const clearPending = () => {
    pendingPrefix = null;
    if (pendingTimer !== null) {
      clearTimeout(pendingTimer);
      pendingTimer = null;
    }
  };

  const invoke = (binding: KeyBinding, event: KeyboardEvent) => {
    const handler = options.getHandler(binding.id);
    if (!handler) return;
    if (event.repeat && !REPEATABLE_BINDINGS.has(binding.id)) return;
    if (handler(event) !== false) {
      event.preventDefault();
    }
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.defaultPrevented) return;
    if (event.isComposing || event.keyCode === 229) {
      clearPending();
      return;
    }
    if (isEditableElement(event.target) || isEditableElement(doc.activeElement)) {
      clearPending();
      return;
    }
    if (options.isDialogOpen?.() || hasOpenDialog(doc) || hasOpenMenu(doc)) {
      clearPending();
      return;
    }

    const bindings = activeBindings(options.getScopes());

    if (event.ctrlKey || event.metaKey || event.altKey) {
      clearPending();
      if (event.altKey || event.shiftKey) return;
      const key = event.key.toLowerCase();
      const modBinding = bindings.find((b) => b.mod && b.keys.length === 1 && b.keys[0].toLowerCase() === key);
      if (modBinding) invoke(modBinding, event);
      return;
    }

    if (MODIFIER_KEYS.has(event.key)) return;

    if (pendingPrefix !== null) {
      const prefix = pendingPrefix;
      clearPending();
      const seqBinding = bindings.find((b) => !b.mod && b.keys.length === 2 && b.keys[0] === prefix && b.keys[1] === event.key);
      if (seqBinding) invoke(seqBinding, event);
      return;
    }

    if (!event.repeat && bindings.some((b) => !b.mod && b.keys.length === 2 && b.keys[0] === event.key)) {
      pendingPrefix = event.key;
      pendingTimer = setTimeout(clearPending, SEQUENCE_TIMEOUT_MS);
      return;
    }

    const singleBinding = bindings.find((b) => !b.mod && b.keys.length === 1 && b.keys[0] === event.key);
    if (singleBinding) invoke(singleBinding, event);
  };

  doc.addEventListener("keydown", onKeyDown);
  return {
    dispose() {
      clearPending();
      doc.removeEventListener("keydown", onKeyDown);
    },
  };
}

type HandlerRef = { current: KeyHandlers };

type KeyboardRegistry = {
  register: (ref: HandlerRef) => () => void;
};

const KeyboardContext = createContext<KeyboardRegistry | null>(null);

export type KeyboardProviderProps = {
  scopes: readonly KeyScope[];
  isDialogOpen?: () => boolean;
  children?: ReactNode;
};

export function KeyboardProvider({ scopes, isDialogOpen, children }: KeyboardProviderProps) {
  const scopesRef = useRef(scopes);
  scopesRef.current = scopes;

  const isDialogOpenRef = useRef(isDialogOpen);
  isDialogOpenRef.current = isDialogOpen;

  const entriesRef = useRef<HandlerRef[]>([]);

  const registryRef = useRef<KeyboardRegistry>({
    register(entry: HandlerRef) {
      entriesRef.current.push(entry);
      return () => {
        const index = entriesRef.current.indexOf(entry);
        if (index !== -1) entriesRef.current.splice(index, 1);
      };
    },
  });

  useEffect(() => {
    const controller = createKeyboardController({
      getScopes: () => scopesRef.current,
      getHandler: (id) => {
        for (let i = entriesRef.current.length - 1; i >= 0; i -= 1) {
          const handler = entriesRef.current[i].current[id];
          if (handler) return handler;
        }
        return undefined;
      },
      isDialogOpen: () => Boolean(isDialogOpenRef.current?.()),
    });
    return () => controller.dispose();
  }, []);

  return createElement(KeyboardContext.Provider, { value: registryRef.current }, children);
}

/** Registers key handlers on the app's single keyboard listener, with an optional standalone fallback for isolated component tests. */
export function useKeyboardScope(handlers: KeyHandlers, fallbackScopes?: readonly KeyScope[]): void {
  const registry = useContext(KeyboardContext);
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;

  const fallbackScopesRef = useRef(fallbackScopes);
  fallbackScopesRef.current = fallbackScopes;
  const hasFallback = Boolean(fallbackScopes && fallbackScopes.length > 0);

  useEffect(() => {
    if (registry) {
      return registry.register(handlersRef);
    }
    if (!hasFallback) return;
    const controller = createKeyboardController({
      getScopes: () => fallbackScopesRef.current ?? [],
      getHandler: (id) => handlersRef.current[id],
    });
    return () => controller.dispose();
  }, [registry, hasFallback]);
}

function isInteractiveJobFocus(target: EventTarget | null): boolean {
  const el = target instanceof Element ? target : document.activeElement;
  if (!(el instanceof Element)) return false;
  const interactive = el.closest(
    'button, a[href], summary, [role="tab"], [role="button"], [role="link"], [role="combobox"], [role="menuitem"], [role="option"], [role="separator"]',
  );
  if (!interactive) return false;
  if (interactive.getAttribute("aria-current") === "page" && interactive.closest('nav[aria-label="Jobs"], nav[aria-label="Live jobs"]')) {
    return false;
  }
  return true;
}

export type JobViewKeyboardOptions = {
  orderedJobIds: readonly string[];
  jobId: string | null;
  detail: { state: string; pending_question: unknown } | null;
  busy: boolean;
  announce: (message: string) => void;
  onSelectJob: (id: string, options?: { replace?: boolean }) => void;
  onTabChange: (tab: DashboardTab) => void;
  onFocusDetail: () => void;
  onOpenCancel: () => void;
  onRetry: () => void;
  onOpenAnswer: () => void;
  onFocusSearch?: () => boolean;
  fallbackScopes: readonly KeyScope[];
};

/** Shared list and detail keyboard handlers for JobsView and LiveView. */
export function useJobViewKeyboard({
  orderedJobIds,
  jobId,
  detail,
  busy,
  announce,
  onSelectJob,
  onTabChange,
  onFocusDetail,
  onOpenCancel,
  onRetry,
  onOpenAnswer,
  onFocusSearch,
  fallbackScopes,
}: JobViewKeyboardOptions): void {
  const selectStep = (delta: 1 | -1) => {
    if (orderedJobIds.length === 0) {
      announce("No jobs to select");
      return;
    }
    const index = jobId ? orderedJobIds.indexOf(jobId) : -1;
    if (index === -1) {
      onSelectJob(orderedJobIds[0], { replace: true });
      return;
    }
    const nextIndex = index + delta;
    if (nextIndex < 0) {
      announce("Already at the first job");
      return;
    }
    if (nextIndex >= orderedJobIds.length) {
      announce("Already at the last job");
      return;
    }
    onSelectJob(orderedJobIds[nextIndex], { replace: true });
  };

  const selectTab = (nextTab: DashboardTab) => {
    if (!jobId || !detail) {
      announce("No job selected");
      return;
    }
    onTabChange(nextTab);
  };

  const handlers: KeyHandlers = {
    "list.next": () => selectStep(1),
    "list.prev": () => selectStep(-1),
    "list.focusDetail": (event) => {
      if (isInteractiveJobFocus(event.target)) return false;
      if (!jobId) {
        announce("No job selected");
        return true;
      }
      onFocusDetail();
      return true;
    },
    "detail.tab.transcript": () => selectTab("transcript"),
    "detail.tab.prompt": () => selectTab("prompt"),
    "detail.tab.result": () => selectTab("result"),
    "detail.tab.metadata": () => selectTab("metadata"),
    "detail.cancel": () => {
      if (!jobId || !detail) {
        announce("No job selected");
        return;
      }
      if (busy) {
        announce("Action in progress");
        return;
      }
      if (detail.state !== "queued" && detail.state !== "running") {
        announce(`Cannot cancel a ${detail.state} job`);
        return;
      }
      onOpenCancel();
    },
    "detail.retry": () => {
      if (!jobId || !detail) {
        announce("No job selected");
        return;
      }
      if (busy) {
        announce("Action in progress");
        return;
      }
      if (!isTerminalJobState(detail.state)) {
        announce(`Cannot retry a ${detail.state} job`);
        return;
      }
      onRetry();
    },
    "detail.answer": () => {
      if (!jobId || !detail) {
        announce("No job selected");
        return;
      }
      if (busy) {
        announce("Action in progress");
        return;
      }
      if (!detail.pending_question) {
        announce("No pending question to answer");
        return;
      }
      onOpenAnswer();
    },
  };

  if (onFocusSearch) {
    handlers["jobs.search"] = onFocusSearch;
  }

  useKeyboardScope(handlers, fallbackScopes);
}

/** A lane of columns, each holding card IDs in visual order. */
export type BoardLaneGrid = readonly (readonly string[])[];

export type BoardMoveDirection = "prevColumn" | "nextColumn" | "nextCard" | "prevCard";

export type BoardSelectionResult = { cardId: string } | { reason: string };

function findFirstBoardCard(lanes: readonly BoardLaneGrid[]): string | null {
  for (const lane of lanes) {
    for (const column of lane) {
      if (column.length > 0) return column[0];
    }
  }
  return null;
}

function locateBoardCard(lanes: readonly BoardLaneGrid[], cardId: string): { lane: number; col: number; row: number } | null {
  for (let lane = 0; lane < lanes.length; lane += 1) {
    for (let col = 0; col < lanes[lane].length; col += 1) {
      const row = lanes[lane][col].indexOf(cardId);
      if (row !== -1) return { lane, col, row };
    }
  }
  return null;
}

function findNearestLaneWithCards(lanes: readonly BoardLaneGrid[], preferredLane: number, col: number): number | null {
  if (lanes[preferredLane]?.[col]?.length) return preferredLane;
  for (let offset = 1; offset < lanes.length; offset += 1) {
    const down = preferredLane + offset;
    if (down < lanes.length && lanes[down]?.[col]?.length) return down;
    const up = preferredLane - offset;
    if (up >= 0 && lanes[up]?.[col]?.length) return up;
  }
  return null;
}

export function moveBoardSelection(lanes: readonly BoardLaneGrid[], currentId: string | null, direction: BoardMoveDirection): BoardSelectionResult {
  const first = findFirstBoardCard(lanes);
  if (!first) return { reason: "No cards to select" };

  const pos = currentId ? locateBoardCard(lanes, currentId) : null;
  if (!pos) return { cardId: first };

  if (direction === "nextCard") {
    const column = lanes[pos.lane][pos.col];
    if (pos.row + 1 < column.length) return { cardId: column[pos.row + 1] };
    for (let lane = pos.lane + 1; lane < lanes.length; lane += 1) {
      const nextCol = lanes[lane][pos.col];
      if (nextCol && nextCol.length > 0) return { cardId: nextCol[0] };
    }
    return { reason: "Already at the last card in this column" };
  }

  if (direction === "prevCard") {
    const column = lanes[pos.lane][pos.col];
    if (pos.row - 1 >= 0) return { cardId: column[pos.row - 1] };
    for (let lane = pos.lane - 1; lane >= 0; lane -= 1) {
      const prevCol = lanes[lane][pos.col];
      if (prevCol && prevCol.length > 0) return { cardId: prevCol[prevCol.length - 1] };
    }
    return { reason: "Already at the first card in this column" };
  }

  const colCount = lanes[pos.lane]?.length ?? 0;
  const step = direction === "nextColumn" ? 1 : -1;
  for (let col = pos.col + step; col >= 0 && col < colCount; col += step) {
    const laneIndex = findNearestLaneWithCards(lanes, pos.lane, col);
    if (laneIndex !== null) {
      const targetColumn = lanes[laneIndex][col];
      return { cardId: targetColumn[Math.min(pos.row, targetColumn.length - 1)] };
    }
  }
  return { reason: direction === "nextColumn" ? "Already at the last column" : "Already at the first column" };
}

function isInteractiveBoardFocus(target: EventTarget | null): boolean {
  const el = target instanceof Element ? target : document.activeElement;
  if (!(el instanceof Element)) return false;
  const interactive = el.closest(
    'button, a[href], summary, [role="tab"], [role="button"], [role="link"], [role="combobox"], [role="menuitem"], [role="option"], [role="separator"]',
  );
  if (!interactive) return false;
  if (interactive.hasAttribute("data-board-card")) return false;
  return true;
}

export type BoardViewKeyboardOptions = {
  lanes: readonly BoardLaneGrid[];
  selectedCardId: string | null;
  canMoveSelected: () => { ok: true } | { ok: false; reason: string };
  announce: (message: string) => void;
  onSelectCard: (cardId: string) => void;
  onOpenCard: (cardId: string) => void;
  onOpenMoveMenu: (cardId: string) => void;
  fallbackScopes?: readonly KeyScope[];
};

const BOARD_DEFAULT_FALLBACK_SCOPES: readonly KeyScope[] = ["board"];

/** Board keyboard handlers for column/row selection, opening a card, and opening its move menu. */
export function useBoardViewKeyboard({
  lanes,
  selectedCardId,
  canMoveSelected,
  announce,
  onSelectCard,
  onOpenCard,
  onOpenMoveMenu,
  fallbackScopes = BOARD_DEFAULT_FALLBACK_SCOPES,
}: BoardViewKeyboardOptions): void {
  const step = (direction: BoardMoveDirection) => {
    const result = moveBoardSelection(lanes, selectedCardId, direction);
    if ("cardId" in result) onSelectCard(result.cardId);
    else announce(result.reason);
  };

  useKeyboardScope(
    {
      "board.prevColumn": () => step("prevColumn"),
      "board.nextColumn": () => step("nextColumn"),
      "board.nextCard": () => step("nextCard"),
      "board.prevCard": () => step("prevCard"),
      "board.open": (event) => {
        if (isInteractiveBoardFocus(event.target)) return false;
        if (!selectedCardId) {
          announce("No card selected");
          return true;
        }
        onOpenCard(selectedCardId);
        return true;
      },
      "board.move": () => {
        if (!selectedCardId) {
          announce("No card selected");
          return;
        }
        const check = canMoveSelected();
        if (!check.ok) {
          announce(check.reason);
          return;
        }
        onOpenMoveMenu(selectedCardId);
      },
    },
    fallbackScopes,
  );
}
