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
  readonly costUsd: number | null;
  readonly numTurns: number | null;
};

export type RunStats = {
  toolCount: number;
  turnCount: number;
  telemetry: Telemetry | null;
  costUsd: number | null;
  numTurns: number | null;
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
    costUsd: null,
    numTurns: null,
  };
}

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
  let { toolCount, messageCount, assistantRowCount, attempt: latestAttempt, telemetry, costUsd, numTurns } = state;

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
    latestAttempt = attempt;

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
        if (ts !== undefined && row.ts !== undefined) row.durationMs = Math.max(0, ts - row.ts);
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
      costUsd = finiteNumber(data.cost_usd);
      numTurns = finiteNumber(data.num_turns);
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
    costUsd,
    numTurns,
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
    if (lastRunning !== undefined) {
      currentStep = state.rows[lastRunning] ?? null;
    } else {
      for (let i = state.rows.length - 1; i >= 0 && !currentStep; i--) {
        const row = state.rows[i];
        if (row && (row.kind === "assistant" || row.kind === "thinking")) currentStep = row;
      }
    }
  }
  return {
    toolCount: state.toolCount,
    turnCount: state.numTurns ?? (state.messageCount || state.assistantRowCount),
    telemetry: state.telemetry,
    costUsd: state.costUsd,
    numTurns: state.numTurns,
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
