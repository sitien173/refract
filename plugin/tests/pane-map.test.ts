// The map, the braille view, the options, and the transcript folding of the Refract pane.
// Some cases are adapted from lot-map hooks/braille.test.tsx (MIT, see hooks/pane/LICENSE-lot-map).
import { expect, mock, test } from 'claude-code/testing';

import type { Board, Entry } from '../types';
import { brailleSize, FRAME_MS, nextFrameIn, packCells, paintBraille, rowsOf } from '../hooks/pane/braille';
import { drawMap } from '../hooks/pane/draw';
import { baseOf, setupFrom } from '../hooks/pane/setup';
import { STATIONS, stationsOf } from '../hooks/pane/stations';
import { schemeFrom } from '../hooks/pane/terminal';
import {
  blockerTexts,
  clockTime,
  countText,
  currentPhaseText,
  currentStepText,
  doneText,
  foldDone,
  foldRows,
  freshnessText,
  groupText,
  isIssue,
  lineText,
  phaseItem,
  stepItem,
  toolSummary,
} from '../hooks/pane/pane';
import type { Plan } from '../hooks/pane/pane';
import { applyEvents, applyFailure, applyPage, emptyTranscript, parsePage } from '../hooks/pane/transcript';
import type { Line } from '../hooks/pane/transcript';

const NOW = 1_000_000;
const EMPTY: Board = { entries: [], counts: {} };

const entry = (station: Entry['station'], startedAt: number, more: Partial<Entry> = {}): Entry => ({
  id: station + String(startedAt),
  station,
  label: station,
  from: 'core',
  startedAt,
  endedAt: startedAt + 10,
  status: 'ok',
  ...more,
});
const running = (station: Entry['station'], startedAt: number): Entry => entry(station, startedAt, { status: 'run', endedAt: undefined });

test('agents map to their station and gate, and other agents go to general', () => {
  expect(stationsOf('advise')).toEqual({ agent: 'advise', gate: 'plan' });
  expect(stationsOf('worker')).toEqual({ agent: 'worker', gate: 'execute' });
  expect(stationsOf('review')).toEqual({ agent: 'review', gate: 'verify' });
  expect(stationsOf('docs')).toEqual({ agent: 'general', gate: undefined });
  for (const name of ['refract-worker-x', 'refract-worker-review-page-2', 'worker-subagent']) {
    expect(stationsOf(name)).toEqual({ agent: 'worker', gate: 'execute' });
  }
  for (const name of ['review-subagent', 'refract-reviewer-x', 'code-review']) expect(stationsOf(name)).toEqual({ agent: 'review', gate: 'verify' });
  expect(stationsOf('example-mate')).toEqual({ agent: 'general', gate: undefined });
});

test('the SVG map shows every station and the REFRACT core', () => {
  const svg = drawMap(EMPTY, NOW, setupFrom({}));
  for (const s of STATIONS) expect(svg).toContain('>' + s.label + '<');
  expect(svg).toContain('>REFRACT<');
  expect(svg).toContain('>coordinator<');
});

test('with motion reduced the SVG map has no pulse, beat, or breath, and keeps only the slow clock hands and fades', () => {
  const board: Board = { entries: [running('worker', NOW - 100)], counts: { worker: 1 } };
  const full = drawMap(board, NOW, setupFrom({}));
  const still = drawMap(board, NOW, setupFrom({ motion: 'reduced' }));
  expect(full).toContain('dur="1.4s"');
  expect(full).toContain('attributeName="r"');
  expect(still).not.toContain('dur="1.4s"');
  expect(still).not.toContain('attributeName="r"');
  expect(still).not.toContain('attributeName="cx"');
  expect(still.match(/repeatCount="indefinite"/g)).toHaveLength(1);
});

test('with motion reduced the braille map keeps one picture until a color changes', () => {
  const board: Board = { entries: [running('worker', NOW - 60_000), entry('advise', NOW - 100)], counts: { worker: 1, advise: 1 } };
  const at = (now: number, options: Record<string, unknown>): string => packCells(paintBraille(board, now, setupFrom(options), 60, 21));
  expect(at(NOW, {})).not.toBe(at(NOW + 200, {}));
  expect(at(NOW, { motion: 'reduced' })).toBe(at(NOW + 200, { motion: 'reduced' }));
  expect(nextFrameIn({ entries: [entry('worker', NOW - 100)], counts: {} }, NOW, setupFrom({}))).toBe(FRAME_MS);
  expect(nextFrameIn({ entries: [running('worker', NOW - 60_000)], counts: {} }, NOW, setupFrom({ motion: 'reduced' }))).toBeUndefined();
  expect(nextFrameIn(EMPTY, NOW, setupFrom({}))).toBeUndefined();
});

test('the braille map writes the station names in ASCII', () => {
  const grid = rowsOf(paintBraille(EMPTY, NOW, setupFrom({ terminalView: 'braille' }), 60, 21)).join('\n');
  for (const s of STATIONS) expect(grid).toContain(s.label);
  expect(grid).toContain('REFRACT');
});

test('the braille map needs 50 columns and 25 rows of body, and grows to 76 by 21', () => {
  expect(brailleSize(50, 25)).toEqual({ columns: 50, rows: 17 });
  expect(brailleSize(200, 90)).toEqual({ columns: 76, rows: 21 });
  expect(brailleSize(49, 90)).toBeUndefined();
  expect(brailleSize(200, 24)).toBeUndefined();
});

test('with terminalView braille, a wide terminal pane draws the map as a Raster above the rows', { options: { terminalView: 'braille' } }, async ($, on) => {
  mock.clock(on, { now: NOW });
  on('ui.blit', () => ({ value: {} }) as never);
  const props = { title: 'Refract', isFocused: false, bodyColumns: 60, placement: 'dock', scroll: { offset: 0, bodyRows: 40 }, view: {} };
  const ui = await $.ui.mount({ plugin: 'refract', component: 'Pane', requestId: 'refract', props, surface: 'terminal' } as never);
  const raster = await ui.find({ type: 'Raster' });
  expect(raster?.props.columns).toBe(60);
  expect(raster?.props.rows).toBe(21);
  await ui.unmount();

  const narrow = await $.ui.mount({ plugin: 'refract', component: 'Pane', requestId: 'refract', props: { ...props, bodyColumns: 49 }, surface: 'terminal' } as never);
  expect(await narrow.find({ type: 'Raster' })).toBeUndefined();
  await narrow.unmount();
});

test('with terminalView text, the terminal pane draws no map', async ($, on) => {
  mock.clock(on, { now: NOW });
  const props = { title: 'Refract', isFocused: false, bodyColumns: 60, placement: 'dock', scroll: { offset: 0, bodyRows: 40 }, view: {} };
  const ui = await $.ui.mount({ plugin: 'refract', component: 'Pane', requestId: 'refract', props, surface: 'terminal' } as never);
  expect(await ui.find({ type: 'Raster' })).toBeUndefined();
  await ui.unmount();
});

test('options fall back to their defaults, and only a loopback refract_url gives a transcript base', () => {
  expect(setupFrom({})).toMatchObject({ theme: 'auto', motion: 'full', terminalView: 'text', base: 'http://127.0.0.1:8765' });
  expect(setupFrom({ theme: 'blue', motion: 'slow', terminalView: 'picture' })).toMatchObject({ theme: 'auto', motion: 'full', terminalView: 'text' });
  expect(baseOf('http://localhost:9000/mcp')).toBe('http://localhost:9000');
  expect(baseOf('http://[::1]:8765/mcp')).toBe('http://[::1]:8765');
  expect(baseOf('https://example.com/mcp')).toBeUndefined();
  expect(baseOf('http://127.0.0.1.example.com/mcp')).toBeUndefined();
});

test('COLORFGBG picks the light or dark braille palette', () => {
  expect(schemeFrom('0;15')).toBe('light');
  expect(schemeFrom('15;0')).toBe('dark');
  expect(schemeFrom(undefined)).toBeUndefined();
});

test('transcript pages advance the cursor, and the end, a missing transcript, and failures are told apart', () => {
  const page = parsePage(JSON.stringify({ events: [{ kind: 'file.changed', data: { path: 'a.py' } }], next: 4, has_more: false, available: true, terminal: false }));
  const t = applyPage(emptyTranscript('j1'), page!);
  expect(t).toMatchObject({ next: 4, done: false });
  expect(t.lines).toEqual([{ kind: 'file', text: 'a.py', attempt: 1 }]);
  expect(applyPage(t, { events: [], next: 4, hasMore: false, available: true, terminal: true }).done).toBe(true);
  expect(applyPage(t, { events: [], next: 4, hasMore: false, available: false, terminal: true }).note).toBe('No transcript for this job');
  expect(parsePage('not json')).toBeUndefined();
  let failed = applyFailure(t, 500);
  failed = applyFailure(failed, undefined);
  expect(failed.done).toBe(false);
  expect(applyFailure(failed, 502)).toMatchObject({ done: true, note: 'Refract daemon not reachable' });
});

test('tool rows keep a short detail of their input and the transcript counts each tool', () => {
  const started = (id: string, tool: string, input: unknown) => ({ kind: 'tool.started', entity_id: id, data: { tool, input } });
  const t = applyEvents(emptyTranscript('j1'), [
    started('t1', 'Read', { file_path: '/home/me/repo/plugin/hooks/pane/register.tsx' }),
    started('t2', 'Read', { path: 'src/app.py' }),
    started('t3', 'Bash', { command: 'uv run pytest -q', description: 'Run the server tests' }),
    started('t4', 'Bash', { command: ['echo', 'hi'] }),
  ]);
  expect(t.lines.map((l) => l.detail)).toEqual(['…/hooks/pane/register.tsx', 'src/app.py', 'Run the server tests', undefined]);
  expect(t.toolCounts).toEqual({ Read: 2, Bash: 2 });
  expect(toolSummary(t.toolCounts)).toBe(' · 4 tools: 2 Read, 2 Bash');
  expect(toolSummary({})).toBe('');
  expect(lineText({ kind: 'tool', text: 'Read', attempt: 1, state: 'completed', detail: 'src/app.py' })).toBe('✓ Read src/app.py');
});

test('a run of finished rows of one tool folds into one group, and a running or failed row stays its own', () => {
  const tool = (entity: string, text: string, state: string, detail?: string): Line => ({ kind: 'tool', text, attempt: 1, entity, state, ...(detail ? { detail } : {}) });
  const rows = foldRows([
    tool('a', 'Read', 'completed', 'a.ts'),
    tool('b', 'Read', 'completed', 'b.ts'),
    tool('c', 'Read', 'completed', 'c.ts'),
    tool('d', 'Bash', 'completed'),
    tool('e', 'Read', 'error'),
    tool('f', 'Read', 'completed'),
    tool('g', 'Read', 'completed'),
    { kind: 'assistant', text: 'Done', attempt: 1 },
    tool('h', 'Read', 'running'),
  ]);
  expect(rows.map((r) => ('line' in r ? lineText(r.line) : `[${r.key}] ${groupText(r.lines)}`))).toEqual([
    '[1:a] ✓ Read ×3 · c.ts',
    '✓ Bash',
    '✕ Read',
    '[1:f] ✓ Read ×2',
    'Done',
    '● Read',
  ]);
});

test('runs of thinking rows fold, and the issues filter keeps failed tools, notices, and changed files', () => {
  const think = (text: string): Line => ({ kind: 'thinking', text, attempt: 1 });
  const rows = foldRows([think('a'), think('b'), { kind: 'assistant', text: 'x', attempt: 1 }, think('c')]);
  expect(rows.map((r) => ('line' in r ? lineText(r.line) : `[${r.key}] ${groupText(r.lines)}`))).toEqual(['[1:thinking@0] … thinking ×2 · b', 'x', '… c']);
  const lines: Line[] = [
    { kind: 'tool', text: 'Bash', attempt: 1, state: 'error' },
    { kind: 'tool', text: 'Read', attempt: 1, state: 'completed' },
    { kind: 'tool', text: 'Read', attempt: 1, state: 'running' },
    { kind: 'notice', text: 'n', attempt: 1 },
    { kind: 'file', text: 'a.py', attempt: 1 },
    { kind: 'assistant', text: 'x', attempt: 1 },
  ];
  expect(lines.filter(isIssue).map(lineText)).toEqual(['✕ Bash', '! n', '✎ a.py']);
});

const PLAN: Plan = {
  slug: 'demo',
  status: 'ACTIVE',
  revision: 80,
  mentions: 0,
  phases: [
    { number: 1, title: 'Store', status: 'done' },
    { number: 2, title: 'Tools', status: 'done' },
    { number: 3, title: 'Docs', status: 'reviewing' },
    { number: 4, title: 'Ship', status: 'todo' },
  ],
};

test('finished checklist rows fold into runs, except a single row and a phase with a job under it', () => {
  const items = PLAN.phases.map(phaseItem);
  const rows = foldDone(items);
  expect(rows.map((r) => ('item' in r ? r.item.key : r.key))).toEqual(['done-phase-1', 'phase-3', 'phase-4']);
  expect(foldDone(items, (phase) => phase === 2).map((r) => ('item' in r ? r.item.key : r.key))).toEqual(['phase-1', 'phase-2', 'phase-3', 'phase-4']);
  expect(foldDone([items[0]!, items[2]!]).every((r) => 'item' in r)).toBe(true);
});

test('a folded run names its phases and counts its steps', () => {
  const phases = PLAN.phases.slice(0, 2).map(phaseItem);
  expect(doneText(phases)).toBe('✓ Phases 1 to 2 done');
  expect(doneText([phaseItem({ number: 1, title: 'A', status: 'done' }), phaseItem({ number: 3, title: 'C', status: 'done' })])).toBe('✓ Phases 1, 3 done');
  const steps = [stepItem({ title: 'Build', status: 'done' }, 0), stepItem({ title: 'Lint', status: 'skipped' }, 1)];
  expect(doneText(steps)).toBe('✓ 2 steps done or skipped');
  expect(doneText([phases[0]!, steps[0]!])).toBe('✓ Phase 1 and 1 step done');
});

test('counts read as words', () => {
  expect(countText(6, 8, 'step')).toBe('6 of 8 steps done');
  expect(countText(0, 1, 'phase')).toBe('0 of 1 phase done');
});

test('the current phase comes from the board state, else the first phase in work, else is unknown', () => {
  expect(currentPhaseText({ ...PLAN, currentPhase: 2 })).toBe('2 Tools · done');
  expect(currentPhaseText(PLAN)).toBe('3 Docs · reviewing');
  expect(currentPhaseText({ ...PLAN, currentPhase: 9 })).toBe('9 · not on the board');
  expect(currentPhaseText({ ...PLAN, phases: [{ number: 1, title: 'Store', status: 'todo' }] })).toBeNull();
});

test('the current step is the step in progress, or says that none is', () => {
  const c = (statuses: ('done' | 'pending' | 'in_progress' | 'skipped')[]) => ({ title: 'x', elapsedMs: null, steps: statuses.map((status, i) => ({ title: `S${i}`, status })) });
  expect(currentStepText(c(['done', 'in_progress']))).toBe('S1');
  expect(currentStepText(c(['done', 'skipped']))).toBe('All steps done');
  expect(currentStepText(c(['done', 'pending']))).toBe('None in progress');
});

test('blockers name a blocked board with its next action, blocked phases, failed steps, and open questions without their text', () => {
  const blocked: Plan = { ...PLAN, status: 'BLOCKED', nextAction: 'Pick an API\nversion', phases: [{ number: 2, title: 'Tools', status: 'blocked' }] };
  const c = { title: 'x', elapsedMs: null, steps: [{ title: 'Audit', status: 'failed' as const }] };
  expect(blockerTexts(c, blocked, [{ job: 'abcdef1234', agent: 'worker' }], [])).toEqual([
    'Plan board demo is BLOCKED · next action: Pick an API version',
    'Phase 2 Tools is blocked',
    'Coordinator step failed: Audit',
    'worker abcdef12 asked a question that waits for an answer',
  ]);
  expect(blockerTexts(null, { ...PLAN, status: 'BLOCKED' }, [], [])).toEqual(['Plan board demo is BLOCKED · next action: Not set']);
  expect(blockerTexts(null, PLAN, [], [])).toEqual([]);
});

test('freshness shows the age while the poll runs, stale past 2.5 intervals, and the time once it stops', () => {
  const f = { updatedAt: 10_000, updatedWall: new Date(2026, 0, 2, 9, 5, 7).getTime(), polling: true, pollMs: 3_000 };
  expect(freshnessText(f, 12_000)).toEqual({ text: 'Updated 2s ago · job list checked every 3s', tone: 'fresh' });
  expect(freshnessText(f, 17_500)).toEqual({ text: 'Updated 7s ago · job list checked every 3s', tone: 'fresh' });
  expect(freshnessText(f, 17_501)).toEqual({ text: 'Stale: no update for 7s · job list checked every 3s', tone: 'stale' });
  expect(freshnessText({ ...f, polling: false }, 99_000)).toEqual({ text: 'Updated at 09:05:07 · checks paused until the next Refract call', tone: 'paused' });
  expect(freshnessText({ ...f, updatedAt: null, updatedWall: null }, 0).text).toBe('Waiting for the first update · job list checked every 3s');
  expect(freshnessText({ ...f, updatedAt: null, updatedWall: null, polling: false }, 0).text).toBe('Not updated yet');
  expect(clockTime(null)).toBe('Unknown');
});
