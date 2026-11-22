export type TranscriptRow = {
  id: string;
  attempt: number;
  kind: string;
  text: string;
  entity?: string;
  data?: Record<string, unknown>;
  state?: string;
  output?: string;
  input?: unknown;
  truncated?: boolean;
  /** Epoch ms of the first event of the row; absent on transcripts recorded before `ts`. */
  ts?: number;
  /** Tool run time from `ts` at both ends; absent when either end lacks `ts`. */
  durationMs?: number;
};

export type StreamEvent = Record<string, unknown>;

export type Telemetry = {
  context_used: number | null;
  context_window: number | null;
  input: number | null;
  output: number | null;
  cache_read: number | null;
  cache_write: number | null;
};

export type AttemptSummary = {
  attempt: number;
  status: string | null;
  outcome: string | null;
  errorCode: string | null;
  costUsd: number | null;
  numTurns: number | null;
};

export type TranscriptState = {
  readonly rows: readonly TranscriptRow[];
  readonly toolIndices: ReadonlyMap<string, number>;
  /** Row indices of tools without a completion, in creation order. */
  readonly runningTools: readonly number[];
  /** Index of the last assistant or thinking row while it can still take deltas. */
  readonly activeIndex: number | null;
  readonly toolCount: number;
  readonly messageCount: number;
  readonly assistantRowCount: number;
  readonly attempt: number | null;
  readonly telemetry: Telemetry | null;
  /** Summary from the latest `attempt.finished`. */
  readonly lastAttempt: AttemptSummary | null;
  /** Sum of `cost_usd` over every finished attempt. */
  readonly totalCostUsd: number | null;
};

export type RunStats = {
  toolCount: number;
  turnCount: number;
  telemetry: Telemetry | null;
  /** Persisted cost of the latest attempt; null until that attempt finishes. */
  costUsd: number | null;
  /** Persisted turn count of the latest attempt; null until that attempt finishes. */
  numTurns: number | null;
  /** Cost summed over every finished attempt. */
  totalCostUsd: number | null;
  /** Latest `attempt.finished`, which may belong to an earlier attempt than `attempt`. */
  lastAttempt: AttemptSummary | null;
  /** Attempt number of the latest event; it can exceed `targetCount` because retries add attempts. */
  attempt: number | null;
  /** Number of configured targets from the job detail, not an attempt limit. */
  targetCount: number | null;
  currentStep: TranscriptRow | null;
};

const DEFAULT_ATTEMPT = 1;
const TELEMETRY_KEYS = ["context_used", "context_window", "input", "output", "cache_read", "cache_write"] as const;

export function initialTranscriptState(): TranscriptState {
  return {
    rows: [],
    toolIndices: new Map(),
    runningTools: [],
    activeIndex: null,
    toolCount: 0,
    messageCount: 0,
    assistantRowCount: 0,
    attempt: null,
    telemetry: null,
    lastAttempt: null,
    totalCostUsd: null,
  };
}

const stringOrNull = (value: unknown): string | null => (typeof value === "string" ? value : null);

const finiteNumber = (value: unknown): number | null => (typeof value === "number" && Number.isFinite(value) ? value : null);

/**
 * Incrementally applies raw stream events to a transcript state.
 * Rows are creation-numbered with IDs `${kind}-${n}`, tool events pair by
 * `${attempt}:${entity}` (an empty-entity completion pairs with the oldest
 * running tool of its attempt), consecutive deltas of one message merge into one
 * row, and each batch copies the row array once and copies only the rows it changes.
 */
export function apply(state: TranscriptState = initialTranscriptState(), events: readonly StreamEvent[]): TranscriptState {
  if (events.length === 0) return state;

  const nextRows: TranscriptRow[] = [...state.rows];
  const initialRowCount = state.rows.length;
  const clonedIndices = new Set<number>();

  let nextToolIndices = state.toolIndices;
  let toolIndicesCopied = false;

  let runningTools = state.runningTools as number[];
  let runningToolsCopied = false;

  let activeIndex = state.activeIndex;
  let { toolCount, messageCount, assistantRowCount, attempt: latestAttempt, telemetry, lastAttempt, totalCostUsd } = state;

  const ensureRowCloned = (index: number): TranscriptRow => {
    const existing = nextRows[index];
    if (!existing) throw new Error(`Row index out of range: ${index}`);
    if (index < initialRowCount && !clonedIndices.has(index)) {
      const cloned = { ...existing };
      nextRows[index] = cloned;
      clonedIndices.add(index);
      return cloned;
    }
    return existing;
  };

  const editRunningTools = () => {
    if (!runningToolsCopied) {
      runningTools = [...runningTools];
      runningToolsCopied = true;
    }
    return runningTools;
  };

  const pushRow = (row: TranscriptRow) => {
    const index = nextRows.length;
    nextRows.push(row);
    return index;
  };

  /** Appends to the active row of the same kind and message, or starts a new row. */
  const appendDelta = (kind: "assistant" | "thinking", entity: string, attempt: number, text: string, ts: number | undefined, truncated: boolean) => {
    const previous = activeIndex !== null ? nextRows[activeIndex] : null;
    const continues = Boolean(previous && previous.kind === kind && previous.entity === (entity || undefined) && previous.attempt === attempt);
    let row: TranscriptRow;
    if (continues && activeIndex !== null) {
      row = ensureRowCloned(activeIndex);
    } else {
      row = { id: `${kind}-${nextRows.length}`, attempt, kind, entity: entity || undefined, text: "" };
      if (ts !== undefined) row.ts = ts;
      activeIndex = pushRow(row);
      if (kind === "assistant") assistantRowCount += 1;
    }
    row.text += text;
    if (truncated) row.truncated = true;
  };

  for (const event of events) {
    const kind = String(event.kind ?? event.type ?? "unknown");
    const data = (event.data && typeof event.data === "object" ? event.data : event) as Record<string, unknown>;
    const attempt = Number(event.attempt ?? data.attempt ?? DEFAULT_ATTEMPT);
    const entity = String(event.entity_id ?? data.entity_id ?? "");
    const ts = finiteNumber(event.ts) ?? undefined;
    if (attempt !== latestAttempt) {
      latestAttempt = attempt;
      messageCount = 0;
      assistantRowCount = 0;
    }

    if (kind === "assistant.text.delta") {
      appendDelta("assistant", entity, attempt, String(data.text ?? data.text_delta ?? ""), ts, false);
      continue;
    }

    if (kind === "assistant.reasoning.delta") {
      appendDelta("thinking", entity, attempt, String(data.text ?? ""), ts, data.truncated === true);
      continue;
    }

    if (kind === "assistant.message.started") {
      messageCount += 1;
      activeIndex = null;
      continue;
    }

    if (kind === "assistant.message.completed") {
      const active = activeIndex !== null ? nextRows[activeIndex] : null;
      if (activeIndex !== null && active && active.attempt === attempt && (!entity || active.entity === entity)) {
        ensureRowCloned(activeIndex).state = "completed";
      }
      activeIndex = null;
      continue;
    }

    if (kind.startsWith("tool.")) {
      activeIndex = null;
      const completing = kind === "tool.completed";
      const key = `${attempt}:${entity}`;
      let rowIndex = entity ? nextToolIndices.get(key) : undefined;
      if (rowIndex === undefined && completing && !entity) {
        rowIndex = runningTools.find((index) => nextRows[index]?.attempt === attempt);
      }
      const paired = rowIndex !== undefined;
      if (rowIndex !== undefined && !completing && nextRows[rowIndex]?.state !== "running") {
        // A start that arrives after its completion fills in the name and input.
        const row = ensureRowCloned(rowIndex);
        if (data.tool ?? data.name) row.text = String(data.tool ?? data.name);
        if (data.input !== undefined) row.input = data.input;
        row.data = { ...data, ...row.data };
      }
      if (rowIndex === undefined) {
        const row: TranscriptRow = {
          id: `tool-${nextRows.length}`,
          attempt,
          kind: "tool",
          entity: entity || undefined,
          text: String(data.tool ?? data.name ?? "Tool activity"),
          data,
        };
        if (data.input !== undefined) row.input = data.input;
        if (ts !== undefined) row.ts = ts;
        rowIndex = pushRow(row);
        toolCount += 1;
        if (entity) {
          if (!toolIndicesCopied) {
            nextToolIndices = new Map(nextToolIndices);
            toolIndicesCopied = true;
          }
          (nextToolIndices as Map<string, number>).set(key, rowIndex);
        }
        if (!completing) {
          row.state = "running";
          editRunningTools().push(rowIndex);
        }
      }
      if (completing) {
        const row = ensureRowCloned(rowIndex);
        row.state = String(data.status ?? "completed");
        if (data.output !== undefined) {
          row.output = typeof data.output === "string" ? data.output : JSON.stringify(data.output);
        }
        if (data.truncated === true) row.truncated = true;
        if (paired && ts !== undefined && row.ts !== undefined) row.durationMs = Math.max(0, ts - row.ts);
        row.data = { ...row.data, ...data };
        if (runningTools.includes(rowIndex)) {
          const edited = editRunningTools();
          edited.splice(edited.indexOf(rowIndex), 1);
        }
      }
      continue;
    }

    if (kind === "telemetry.updated") {
      telemetry = Object.fromEntries(TELEMETRY_KEYS.map((name) => [name, finiteNumber(data[name])])) as Telemetry;
      continue;
    }

    if (kind === "attempt.finished") {
      const costUsd = finiteNumber(data.cost_usd);
      lastAttempt = {
        attempt,
        status: stringOrNull(data.status),
        outcome: stringOrNull(data.outcome),
        errorCode: stringOrNull(data.error_code) || null,
        costUsd,
        numTurns: finiteNumber(data.num_turns),
      };
      if (costUsd !== null) totalCostUsd = (totalCostUsd ?? 0) + costUsd;
      activeIndex = null;
      if (runningTools.some((index) => nextRows[index]?.attempt === attempt)) {
        const edited = editRunningTools();
        runningTools = edited.filter((index) => {
          if (nextRows[index]?.attempt !== attempt) return true;
          ensureRowCloned(index).state = "interrupted";
          return false;
        });
      }
      continue;
    }

    activeIndex = null;
    if (kind === "file.changed") {
      const path = String(data.path ?? "");
      pushRow({ id: `file-${nextRows.length}`, attempt, kind: "file", entity: entity || undefined, text: path, data, ...(ts !== undefined && { ts }) });
      continue;
    }
    if (kind === "notice") {
      const text = typeof data.message === "string" ? data.message : JSON.stringify(data);
      pushRow({ id: `notice-${nextRows.length}`, attempt, kind: "notice", entity: entity || undefined, text, data, ...(ts !== undefined && { ts }) });
      continue;
    }

    pushRow({
      id: `event-${nextRows.length}`,
      attempt,
      kind,
      entity: entity || undefined,
      text: typeof data.text === "string" ? data.text : JSON.stringify(data),
      data,
    });
  }

  return {
    rows: nextRows,
    toolIndices: nextToolIndices,
    runningTools,
    activeIndex,
    toolCount,
    messageCount,
    assistantRowCount,
    attempt: latestAttempt,
    telemetry,
    lastAttempt,
    totalCostUsd,
  };
}

/**
 * Rows to display. Once the job is terminal, tools without a completion are
 * `interrupted`; the stored state is not changed and untouched rows keep their identity.
 */
export function selectRows(state: TranscriptState, { terminal }: { terminal: boolean }): readonly TranscriptRow[] {
  if (!terminal || state.runningTools.length === 0) return state.rows;
  const running = new Set(state.runningTools);
  return state.rows.map((row, index) => (running.has(index) ? { ...row, state: "interrupted" } : row));
}

/** Run statistics for the progress header; `targetCount` comes from the job detail. */
export function selectRunStats(state: TranscriptState, { terminal, targetCount }: { terminal: boolean; targetCount?: number | null }): RunStats {
  let currentStep: TranscriptRow | null = null;
  if (!terminal) {
    const lastRunning = state.runningTools[state.runningTools.length - 1];
    const runningRow = lastRunning !== undefined ? state.rows[lastRunning] : undefined;
    if (runningRow && runningRow.attempt === state.attempt) {
      currentStep = runningRow;
    } else {
      for (let i = state.rows.length - 1; i >= 0 && !currentStep; i--) {
        const row = state.rows[i];
        if (!row || row.attempt !== state.attempt) break;
        if (row.kind === "assistant" || row.kind === "thinking") currentStep = row;
      }
    }
  }
  const finished = state.lastAttempt && state.lastAttempt.attempt === state.attempt ? state.lastAttempt : null;
  return {
    toolCount: state.toolCount,
    turnCount: finished?.numTurns ?? (state.messageCount || state.assistantRowCount),
    telemetry: state.telemetry,
    costUsd: finished?.costUsd ?? null,
    numTurns: finished?.numTurns ?? null,
    totalCostUsd: state.totalCostUsd,
    lastAttempt: state.lastAttempt,
    attempt: state.attempt,
    targetCount: targetCount ?? null,
    currentStep,
  };
}

/**
 * Convenience oracle for tests: folds all events in one batch.
 */
export function reduceTranscript(events: readonly StreamEvent[]): TranscriptRow[] {
  return [...apply(initialTranscriptState(), events).rows];
}
