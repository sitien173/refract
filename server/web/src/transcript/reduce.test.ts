import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { apply, initialTranscriptState, reduceTranscript, type StreamEvent, selectRows, selectRunStats } from "./reduce";

const recorded = readFileSync("src/transcript/fixtures/recorded.jsonl", "utf8")
  .split("\n")
  .filter(Boolean)
  .map((line) => JSON.parse(line) as StreamEvent);

const fold = (events: readonly StreamEvent[]) => apply(initialTranscriptState(), events);

it("reduces the recorded stream into typed rows", () => {
  expect(reduceTranscript(recorded).map((r) => r.kind)).toEqual(["thinking", "assistant", "tool", "tool", "tool", "file", "notice", "notice"]);
});
it("merges every reasoning line of one message into one thinking row", () => {
  const [thinking] = reduceTranscript(recorded);
  expect(thinking).toMatchObject({ kind: "thinking", entity: "msg-1" });
  expect(thinking.text).toBe("step 0. step 1. step 2. step 3. step 4. step 5. step 6. step 7. step 8. step 9. step 10. step 11. the key is [REDACTED] then run it.");
  expect(thinking.truncated).toBeUndefined();
});
it("marks a thinking row truncated when its last line is capped", () => {
  const rows = reduceTranscript([
    { attempt: 1, kind: "assistant.reasoning.delta", entity_id: "m", data: { text: "a" } },
    { attempt: 1, kind: "assistant.reasoning.delta", entity_id: "m", data: { text: "b", truncated: true } },
  ]);
  expect(rows).toHaveLength(1);
  expect(rows[0]).toMatchObject({ kind: "thinking", text: "ab", truncated: true });
});
it("keeps text after thinking in its own row and preserves order", () => {
  const rows = reduceTranscript(recorded);
  expect(rows[1]).toMatchObject({ kind: "assistant", text: "Reading the file.", state: "completed" });
});
it("pairs tools with input, output, status, truncated flag, and duration", () => {
  const tools = reduceTranscript(recorded).filter((r) => r.kind === "tool");
  expect(tools[0]).toMatchObject({
    text: "Read",
    state: "completed",
    input: { path: "src/app.py" },
    output: "print('hi')\n",
    durationMs: 400,
  });
  expect(tools[1]).toMatchObject({ text: "Cat", state: "completed", durationMs: 400 });
  expect(tools[1].truncated).toBe(true);
});
it("pairs a completion with an empty entity to the oldest running tool", () => {
  const tools = reduceTranscript(recorded).filter((r) => r.kind === "tool");
  expect(tools[2]).toMatchObject({ text: "Bash", state: "error", durationMs: 400 });
  expect(JSON.parse(tools[2].output ?? "null")).toEqual({ stderr: "denied [REDACTED]", code: 1 });
});
it("pairs empty-entity completions oldest first and never across attempts", () => {
  const rows = reduceTranscript([
    { attempt: 1, kind: "tool.started", entity_id: "", data: { tool: "A" } },
    { attempt: 2, kind: "tool.started", entity_id: "", data: { tool: "B" } },
    { attempt: 2, kind: "tool.started", entity_id: "", data: { tool: "C" } },
    { attempt: 2, kind: "tool.completed", entity_id: "", data: { status: "completed", output: "x" } },
    { attempt: 3, kind: "tool.completed", entity_id: "", data: { status: "completed", output: "y" } },
  ]);
  expect(rows.map((r) => [r.text, r.attempt, r.state])).toEqual([
    ["A", 1, "running"],
    ["B", 2, "completed"],
    ["C", 2, "running"],
    ["Tool activity", 3, "completed"],
  ]);
  expect(rows[1].output).toBe("x");
});
it("builds file change and notice rows", () => {
  const rows = reduceTranscript(recorded);
  expect(rows[5]).toMatchObject({ kind: "file", text: "src/app.py", data: { path: "src/app.py", change: "modified" } });
  expect(rows[6]).toMatchObject({ kind: "notice", text: "rate limited, retrying", data: { level: "error" } });
  expect(rows[7]).toMatchObject({ kind: "notice", text: "resumed", data: { level: "info" } });
});
it("computes run statistics from the recorded stream", () => {
  const stats = selectRunStats(fold(recorded), { terminal: true, targetCount: 2 });
  expect(stats).toMatchObject({
    toolCount: 3,
    turnCount: 3,
    costUsd: 0.0123,
    numTurns: 3,
    attempt: 1,
    targetCount: 2,
    currentStep: null,
    telemetry: { context_used: 165, context_window: 200000, input: 120, output: 45, cache_read: null, cache_write: null },
  });
});
it("counts live turns from assistant messages and the current step from the latest running tool", () => {
  const state = fold(recorded.slice(0, 11));
  const stats = selectRunStats(state, { terminal: false });
  expect(stats).toMatchObject({ toolCount: 2, turnCount: 1, costUsd: null, numTurns: null, telemetry: null, targetCount: null });
  expect(stats.currentStep).toMatchObject({ kind: "tool", text: "Cat", state: "running" });
});
it("uses the latest thinking or text row as the current step when no tool runs", () => {
  const stats = selectRunStats(fold(recorded.slice(0, 3)), { terminal: false });
  expect(stats.currentStep).toMatchObject({ kind: "thinking" });
  expect(selectRunStats(fold(recorded.slice(0, 6)), { terminal: false }).currentStep).toMatchObject({ kind: "assistant" });
});
it("lets attempt exceed target count", () => {
  const stats = selectRunStats(fold([{ attempt: 3, kind: "notice", data: { level: "info", message: "x" } }]), { terminal: false, targetCount: 2 });
  expect(stats).toMatchObject({ attempt: 3, targetCount: 2 });
});
it("reports no running rows after the job is terminal and leaves state untouched", () => {
  const state = fold(recorded.slice(0, 11));
  expect(state.rows.filter((r) => r.state === "running")).toHaveLength(1);
  expect(selectRows(state, { terminal: false })).toBe(state.rows);
  const rows = selectRows(state, { terminal: true });
  expect(rows.filter((r) => r.state === "running")).toHaveLength(0);
  expect(rows.filter((r) => r.state === "interrupted")).toHaveLength(1);
  expect(state.rows.filter((r) => r.state === "running")).toHaveLength(1);
  expect(rows[0]).toBe(state.rows[0]);
  const done = fold(recorded);
  expect(selectRows(done, { terminal: true })).toBe(done.rows);
  expect(selectRunStats(state, { terminal: true }).currentStep).toBeNull();
});
it("reduces legacy envelopes without ts or new kinds", () => {
  const rows = reduceTranscript([
    { kind: "assistant.message.started", entity_id: "m", data: {} },
    { kind: "assistant.text.delta", entity_id: "m", data: { text: "hi" } },
    { kind: "assistant.message.completed", entity_id: "m", data: {} },
    { kind: "tool.started", entity_id: "t", data: { tool: "shell" } },
    { kind: "tool.completed", entity_id: "t", data: { status: "completed", output: "ok" } },
  ]);
  expect(rows).toMatchObject([
    { kind: "assistant", text: "hi", state: "completed" },
    { kind: "tool", text: "shell", state: "completed", output: "ok" },
  ]);
  expect(rows[1].durationMs).toBeUndefined();
  const stats = selectRunStats(fold([{ kind: "assistant.text.delta", entity_id: "m", data: { text: "hi" } }]), { terminal: false });
  expect(stats).toMatchObject({ turnCount: 1, toolCount: 0, attempt: 1, telemetry: null, costUsd: null });
});
it("starts a new assistant row after tool events even when the provider reuses an entity id", () => {
  const rows = reduceTranscript([
    { kind: "assistant.text.delta", entity_id: "msg-1", data: { text: "before" } },
    { kind: "tool.started", entity_id: "t1", data: { tool: "shell" } },
    { kind: "tool.completed", entity_id: "t1", data: { status: "completed" } },
    { kind: "assistant.text.delta", entity_id: "msg-1", data: { text: "after" } },
  ]);
  expect(rows.map((r) => r.kind)).toEqual(["assistant", "tool", "assistant"]);
  expect(rows[2].text).toBe("after");
});
it("shows real unknown kind and safely preserves hostile text", () => {
  const rows = reduceTranscript([
    { kind: "assistant.text.delta", entity_id: "m", data: { text: "<img src=x onerror=alert(1)>" } },
    { kind: "future.kind", data: { value: 1 } },
  ]);
  expect(rows[0].text).toBe("<img src=x onerror=alert(1)>");
  expect(rows[1].kind).toBe("future.kind");
});
it("groups rows by the attempt on the stream envelope even when entity ids repeat across attempts", () => {
  const rows = reduceTranscript([
    {
      seq: 1,
      attempt: 1,
      target_id: "t",
      backend: "codex",
      kind: "assistant.text.delta",
      entity_id: "msg-1",
      data: { text: "first try" },
    },
    {
      seq: 2,
      attempt: 1,
      target_id: "t",
      backend: "codex",
      kind: "tool.started",
      entity_id: "tool-1",
      data: { tool: "shell" },
    },
    {
      seq: 3,
      attempt: 2,
      target_id: "t",
      backend: "codex",
      kind: "assistant.text.delta",
      entity_id: "msg-1",
      data: { text: "second try" },
    },
    {
      seq: 4,
      attempt: 2,
      target_id: "t",
      backend: "codex",
      kind: "tool.started",
      entity_id: "tool-1",
      data: { tool: "shell" },
    },
    {
      seq: 5,
      attempt: 2,
      target_id: "t",
      backend: "codex",
      kind: "tool.completed",
      entity_id: "tool-1",
      data: { status: "completed", output: "ok" },
    },
  ]);
  expect(rows.map((r) => [r.kind, r.attempt, r.text])).toEqual([
    ["assistant", 1, "first try"],
    ["tool", 1, "shell"],
    ["assistant", 2, "second try"],
    ["tool", 2, "shell"],
  ]);
  expect(rows[1].state).toBe("running");
  expect(rows[3]).toMatchObject({ state: "completed", output: "ok" });
});
it("pairs a tool across more than 5000 intervening events", () => {
  const filler = Array.from({ length: 5200 }, (_, i) => ({ kind: "future.kind", data: { text: `row ${i}` } }));
  const rows = reduceTranscript([
    { kind: "tool.started", entity_id: "t1", data: { tool: "shell" } },
    ...filler,
    { kind: "tool.completed", entity_id: "t1", data: { status: "completed", output: "late" } },
  ]);
  expect(rows).toHaveLength(5201);
  expect(rows[0]).toMatchObject({ kind: "tool", text: "shell", state: "completed", output: "late" });
});

function chunk<T>(items: T[], size: number): T[][] {
  const chunks: T[][] = [];
  for (let i = 0; i < items.length; i += size) {
    chunks.push(items.slice(i, i + size));
  }
  return chunks;
}

it("matches reduceTranscript across every two-way split of recorded.jsonl", () => {
  const expected = reduceTranscript(recorded);
  const expectedStats = selectRunStats(fold(recorded), { terminal: false });
  for (let i = 0; i <= recorded.length; i++) {
    const state = apply(apply(initialTranscriptState(), recorded.slice(0, i)), recorded.slice(i));
    expect(state.rows).toEqual(expected);
    expect(selectRunStats(state, { terminal: false })).toEqual(expectedStats);
  }
});

for (const pageSize of [1, 7, 500]) {
  it(`matches reduceTranscript across pages of ${pageSize} events for recorded.jsonl`, () => {
    const expected = reduceTranscript(recorded);
    let state = initialTranscriptState();
    for (const page of chunk(recorded, pageSize)) state = apply(state, page);
    expect(state.rows).toEqual(expected);
  });
}

it("keeps all 6000 rows across pages for a 6000-row transcript", () => {
  const events = Array.from({ length: 6000 }, (_, i) => ({
    kind: "future.kind",
    data: { text: `event ${i}` },
  }));
  const pages = chunk(events, 500);
  let state = initialTranscriptState();
  for (const page of pages) {
    state = apply(state, page);
  }
  expect(state.rows).toHaveLength(6000);
  expect(state.rows[0]?.text).toBe("event 0");
  expect(state.rows[5999]?.text).toBe("event 5999");
  expect(state.rows).toEqual(reduceTranscript(events));
});

it("copies the row array once per batch and only modifies affected rows", () => {
  const initialEvents = [
    { kind: "assistant.text.delta", entity_id: "a1", attempt: 1, data: { text: "hello" } },
    { kind: "tool.started", entity_id: "t1", attempt: 1, data: { tool: "shell" } },
  ];
  const s0 = initialTranscriptState();
  const s1 = apply(s0, initialEvents);
  expect(s1.rows).toHaveLength(2);
  const assistantRowBefore = s1.rows[0];
  const toolRowBefore = s1.rows[1];

  const s2 = apply(s1, [{ kind: "tool.completed", entity_id: "t1", attempt: 1, data: { status: "completed", output: "ok" } }]);
  expect(s2.rows).not.toBe(s1.rows);
  expect(s2.rows[0]).toBe(assistantRowBefore);
  expect(s2.rows[1]).not.toBe(toolRowBefore);
  expect(s2.rows[1]?.state).toBe("completed");
  expect(toolRowBefore?.state).toBe("running");
});
