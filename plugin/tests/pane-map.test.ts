// The map, the braille view, the options, and the transcript folding of the Refract pane.
// Some cases are adapted from lot-map hooks/braille.test.tsx (MIT, see hooks/pane/LICENSE-lot-map).
import { expect, mock, test } from 'claude-code/testing';

import type { Board, Entry } from '../types';
import { brailleSize, FRAME_MS, nextFrameIn, packCells, paintBraille, rowsOf } from '../hooks/pane/braille';
import { drawMap } from '../hooks/pane/draw';
import { baseOf, setupFrom } from '../hooks/pane/setup';
import { STATIONS, stationsOf } from '../hooks/pane/stations';
import { schemeFrom } from '../hooks/pane/terminal';
import { applyFailure, applyPage, emptyTranscript, parsePage } from '../hooks/pane/transcript';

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
  expect(stationsOf('impl')).toEqual({ agent: 'impl', gate: 'execute' });
  expect(stationsOf('review')).toEqual({ agent: 'review', gate: 'verify' });
  expect(stationsOf('docs')).toEqual({ agent: 'general', gate: undefined });
});

test('the SVG map shows every station and the REFRACT core', () => {
  const svg = drawMap(EMPTY, NOW, setupFrom({}));
  for (const s of STATIONS) expect(svg).toContain('>' + s.label + '<');
  expect(svg).toContain('>REFRACT<');
  expect(svg).toContain('>coordinator<');
});

test('with motion reduced the SVG map has no pulse, beat, or breath, and keeps only the slow clock hands and fades', () => {
  const board: Board = { entries: [running('impl', NOW - 100)], counts: { impl: 1 } };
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
  const board: Board = { entries: [running('impl', NOW - 60_000), entry('advise', NOW - 100)], counts: { impl: 1, advise: 1 } };
  const at = (now: number, options: Record<string, unknown>): string => packCells(paintBraille(board, now, setupFrom(options), 60, 21));
  expect(at(NOW, {})).not.toBe(at(NOW + 200, {}));
  expect(at(NOW, { motion: 'reduced' })).toBe(at(NOW + 200, { motion: 'reduced' }));
  expect(nextFrameIn({ entries: [entry('impl', NOW - 100)], counts: {} }, NOW, setupFrom({}))).toBe(FRAME_MS);
  expect(nextFrameIn({ entries: [running('impl', NOW - 60_000)], counts: {} }, NOW, setupFrom({ motion: 'reduced' }))).toBeUndefined();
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
