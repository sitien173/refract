import { describe, expect, mock, test } from 'claude-code/testing';
import { mergeChecklist } from '../hooks/pane/pane';
import { getCoordinatorState, register } from '../hooks/pane/register';

declare function setTimeout(fn: (value?: unknown) => void, ms?: number): unknown;

const TOOL_NAME = 'mcp__refract__refract_progress';
const REFRACT_SUBMIT_TOOL = 'mcp__plugin_refract_refract__submit';
const REFRACT_LIST_TOOL = 'mcp__plugin_refract_refract__list';

type TestBodyArgs = Parameters<Extract<Parameters<typeof test>[1], (...args: never[]) => unknown>>;
type TestEngine = TestBodyArgs[0];
type TestOn = TestBodyArgs[1];

type RegisteredTool = {
  name: string;
  description: string;
  inputSchema?: Record<string, unknown>;
};

type McpCallRecord = {
  server: string;
  tool: string;
  args: Record<string, unknown>;
};

type ProcessRunRecord = {
  argv: readonly string[];
  init?: Record<string, unknown>;
};

type HarnessOptions = {
  gitRoot?: string | null;
  gitRootForCwd?: (cwd: unknown) => string | null;
  gitReject?: boolean;
  onMcpCall?: (call: McpCallRecord) => unknown;
  startNow?: number;
  env?: Record<string, string>;
  toolResult?: (tool: string) => string | undefined;
  fetch?: (url: string) => { status: number; text: string } | Promise<{ status: number; text: string }>;
  /** Answers a process.run call other than git, such as the daemon base helper. */
  processRun?: (argv: readonly string[]) => { exitCode: number; stdout: string } | undefined;
};

const EMPTY_CORE_NODE = { type: 'Box' as const, props: {}, children: [] };

function jsonMcpResult(payload: unknown) {
  return {
    content: [{ type: 'text', text: JSON.stringify(payload) }],
    isError: false,
  };
}

function setupHarness(on: TestOn, options: HarnessOptions = {}) {
  const registered: RegisteredTool[] = [];
  const mcpCalls: McpCallRecord[] = [];
  const processCalls: ProcessRunRecord[] = [];
  const invalidations: string[] = [];
  const opened: string[] = [];
  const fetched: string[] = [];
  const clock = mock.clock(on, { now: options.startNow ?? 1_000 });

  on('session.start', (_$, e) => ({ cwd: e.cwd }));
  on('tool.register', (_$, e) => {
    registered.push({
      name: e.name,
      description: e.description,
      inputSchema: e.inputSchema,
    });
    return { value: { tool: `mcp__refract__${e.name}` } };
  });
  on('process.run', (_$, e) => {
    processCalls.push({ argv: e.argv, init: e.init as Record<string, unknown> | undefined });
    const answered = options.processRun?.(e.argv);
    if (answered !== undefined) {
      return { value: { ...answered, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } };
    }
    if (options.gitReject) {
      return { deny: 'git unavailable' };
    }
    if (options.gitRoot === null) {
      return { value: { exitCode: 128, stdout: '', stderr: 'fatal: not a git repository', isStdoutTruncated: false, isStderrTruncated: false } };
    }
    const rootForCwd = options.gitRootForCwd?.(e.init?.cwd);
    if (rootForCwd === null) {
      return { value: { exitCode: 128, stdout: '', stderr: 'fatal: not a git repository', isStdoutTruncated: false, isStderrTruncated: false } };
    }
    const root = rootForCwd ?? options.gitRoot ?? '/repo';
    return { value: { exitCode: 0, stdout: `${root}\n`, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } };
  });
  on('mcp.call', async (_$, e) => {
    const record: McpCallRecord = { server: e.server, tool: e.tool, args: e.args };
    mcpCalls.push(record);
    if (options.onMcpCall) {
      const outcome = await options.onMcpCall(record);
      if (outcome && typeof outcome === 'object' && ('deny' in outcome || 'value' in outcome)) {
        return outcome as never;
      }
      return { value: outcome as never };
    }
    return { value: jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} }) };
  });
  on('ui.invalidate', (_$, e) => {
    invalidations.push(e.event);
    return { value: undefined };
  });
  on('ui.render', () => EMPTY_CORE_NODE);
  on('ui.open', (_$, e) => {
    opened.push(e.id);
    return { value: { isPlaced: true } } as never;
  });
  on('env.get', (_$, e) => ({ value: options.env?.[e.name] }) as never);
  on('http.fetch', async (_$, e) => {
    fetched.push(e.url);
    const res = options.fetch ? await options.fetch(e.url) : { status: 404, text: '' };
    return { value: { status: res.status, ok: res.status < 400, headers: {}, text: res.text } } as never;
  });
  on('command.register', () => ({ value: undefined }) as never);
  on('process.hookEnv', () => ({ value: { CLAUDE_PLUGIN_ROOT: '/plugin' } }) as never);
  on('tool.call', (_$, e) => ({ result: options.toolResult?.(e.tool) ?? `passthrough:${e.tool}` }));

  return { registered, mcpCalls, processCalls, invalidations, clock, opened, fetched };
}

async function startSession($: TestEngine, cwd = '/repo') {
  await $.session.start({
    cwd,
    surface: 'terminal',
    isInteractive: true,
  });
}

function renderPane(
  $: TestEngine,
  overrides: { surface?: 'terminal' | 'desktop' | 'mobile' | 'vscode' } = {},
) {
  return $.ui.render({
    surface: overrides.surface ?? 'terminal',
    component: 'Pane',
    requestId: 'refract',
    viewport: { columns: 80, rows: 40 },
    props: { id: 'refract', columns: 80, rows: 40, isFocused: false },
  } as never);
}

/** The Coordinator row and the job rows of a pane tree, each row's texts joined. */
function paneRows(node: unknown): string[] {
  const root = node as { children?: unknown[] };
  return (root.children ?? [])
    .flat()
    .filter((c) => (c as { type?: string; props?: { flexDirection?: string } }).type === 'Box' && (c as { props?: { flexDirection?: string } }).props?.flexDirection === 'row')
    .filter((c) => (c as { props?: { key?: string } }).props?.key !== 'transcript')
    .map((c) => extractRenderedLines(c).join(' '));
}

function extractRenderedLines(node: unknown): string[] {
  if (typeof node === 'string') return [node];
  if (!node || typeof node !== 'object') return [];
  const el = node as { type?: string; children?: unknown[] };
  if (el.type === 'Text') {
    const text = (el.children ?? [])
      .map((child) => (typeof child === 'string' ? child : extractRenderedLines(child).join('')))
      .join('');
    return text.length > 0 ? [text] : [];
  }
  const lines: string[] = [];
  for (const child of el.children ?? []) {
    lines.push(...extractRenderedLines(child));
  }
  return lines;
}

function callProgress($: TestEngine, args: Record<string, unknown>) {
  return $.tool.call({ tool: TOOL_NAME, ...args } as never);
}

function errorMessage(res: Record<string, unknown>): string | undefined {
  if (typeof res.deny === 'string') return res.deny;
  if (res.isError === true) {
    if (typeof res.text === 'string') return res.text;
    if (typeof res.result === 'string') return res.result;
  }
  return undefined;
}

type HookFn = ($: unknown, e: Record<string, unknown>, next?: unknown) => unknown;

function mountModuleDirectly() {
  let toolHandler: HookFn | undefined;
  const fakeOn = (event: string, matcherOrHook: unknown, maybeHook?: unknown) => {
    const matcher = typeof matcherOrHook === 'function' ? undefined : (matcherOrHook as Record<string, unknown>);
    const hook = (typeof matcherOrHook === 'function' ? matcherOrHook : maybeHook) as HookFn;
    if (event === 'tool.call' && matcher?.tool === TOOL_NAME) {
      toolHandler = hook;
    }
    return { catch: () => undefined };
  };

  register(fakeOn as never, {} as never);

  return async (args: Record<string, unknown>) => {
    if (!toolHandler) {
      throw new Error('tool.call handler was not registered');
    }
    return (await toolHandler({}, { tool: TOOL_NAME, tool_use_id: 'tu-1', ...args })) as Record<
      string,
      unknown
    >;
  };
}

describe('refract_progress registration', () => {
  test('registers refract_progress tool on session.start', async ($, on) => {
    const { registered } = setupHarness(on);
    await startSession($);

    expect(registered).toHaveLength(1);
    expect(registered[0]?.name).toBe('refract_progress');
    expect(registered[0]?.description).toBeTruthy();
    expect(registered[0]?.inputSchema).toMatchObject({
      type: 'object',
      required: ['title', 'steps'],
    });
  });
});

describe('refract_progress valid input and reply lines', () => {
  test('accepts valid input and returns summary line with active step', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const res = await callProgress($, {
      title: 'Phase 1',
      steps: [
        { title: 'Read design', status: 'done' },
        { title: 'Write tests', status: 'done' },
        { title: 'Run phase review', status: 'in_progress' },
        { title: 'Fix findings', status: 'pending' },
        { title: 'Report', status: 'pending' },
      ],
    });

    expect(errorMessage(res as Record<string, unknown>)).toBeUndefined();
    expect(res.result).toBe('2/5, in_progress: Run phase review');
  });

  test('accepts boundary lengths (1 step, 12 steps, 80-char titles) and all 5 statuses', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const title80 = 'T'.repeat(80);
    const stepTitle80 = 'S'.repeat(80);

    const single = await callProgress($, {
      title: title80,
      steps: [{ title: stepTitle80, status: 'pending' }],
    });
    expect(errorMessage(single as Record<string, unknown>)).toBeUndefined();
    expect(single.result).toBe(`0/1, pending: ${stepTitle80}`);

    const twelve = await callProgress($, {
      title: 'All statuses',
      steps: [
        { title: 'One', status: 'done' },
        { title: 'Two', status: 'done' },
        { title: 'Three', status: 'skipped' },
        { title: 'Four', status: 'failed' },
        { title: 'Five', status: 'in_progress' },
        { title: 'Six', status: 'pending' },
        { title: 'Seven', status: 'pending' },
        { title: 'Eight', status: 'pending' },
        { title: 'Nine', status: 'pending' },
        { title: 'Ten', status: 'pending' },
        { title: 'Eleven', status: 'pending' },
        { title: 'Twelve', status: 'pending' },
      ],
    });
    expect(errorMessage(twelve as Record<string, unknown>)).toBeUndefined();
    expect(twelve.result).toBe('2/12, in_progress: Five');
  });

  test('formats reply line when no step is in_progress', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const failedRes = await callProgress($, {
      title: 'Check',
      steps: [
        { title: 'Setup', status: 'done' },
        { title: 'Build', status: 'failed' },
        { title: 'Verify', status: 'pending' },
      ],
    });
    expect(failedRes.result).toBe('1/3, failed: Build');

    const doneRes = await callProgress($, {
      title: 'Check',
      steps: [
        { title: 'Setup', status: 'done' },
        { title: 'Optional', status: 'skipped' },
      ],
    });
    expect(doneRes.result).toBe('1/2, done');

    const allDoneRes = await callProgress($, {
      title: 'Check',
      steps: [
        { title: 'Setup', status: 'done' },
        { title: 'Ship', status: 'done' },
      ],
    });
    expect(allDoneRes.result).toBe('2/2, done');

    const skippedRes = await callProgress($, {
      title: 'Check',
      steps: [{ title: 'Optional', status: 'skipped' }],
    });
    expect(skippedRes.result).toBe('0/1, skipped');
  });

  test('replaces the entire stored list on subsequent valid calls', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const first = await callProgress($, {
      title: 'First plan',
      steps: [
        { title: 'Step A', status: 'done' },
        { title: 'Step B', status: 'done' },
        { title: 'Step C', status: 'in_progress' },
      ],
    });
    expect(first.result).toBe('2/3, in_progress: Step C');

    const second = await callProgress($, {
      title: 'Second plan',
      steps: [{ title: 'Fresh start', status: 'in_progress' }],
    });
    expect(second.result).toBe('0/1, in_progress: Fresh start');
  });
});

describe('refract_progress validation errors', () => {
  test('rejects invalid top-level title', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const validSteps = [{ title: 'Work', status: 'in_progress' }];

    for (const [label, badTitle, expected] of [
      ['missing title', undefined, /title/i],
      ['non-string title', 123, /title/i],
      ['empty title', '', /title.*blank/i],
      ['whitespace title', '   ', /title.*blank/i],
      ['newline in title', 'Bad\nTitle', /title.*control/i],
      ['tab in title', 'Bad\tTitle', /title.*control/i],
      ['line separator in title', 'Bad\u2028Title', /title.*control/i],
      ['paragraph separator in title', 'Bad\u2029Title', /title.*control/i],
      ['over 80 chars title', 'x'.repeat(81), /title.*80/i],
    ] as const) {
      const payload: Record<string, unknown> = { steps: validSteps };
      if (badTitle !== undefined) payload.title = badTitle;
      const res = await callProgress($, payload);
      const err = errorMessage(res as Record<string, unknown>);
      expect(err, label).toBeDefined();
      expect(err, label).toMatch(expected);
    }
  });

  test('rejects invalid steps array shape and length', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const thirteen = Array.from({ length: 13 }, (_, i) => ({
      title: `Step ${i + 1}`,
      status: 'pending',
    }));

    for (const [label, badSteps] of [
      ['missing steps', undefined],
      ['null steps', null],
      ['object steps', {}],
      ['empty steps', []],
      ['13 steps', thirteen],
    ] as const) {
      const payload: Record<string, unknown> = { title: 'Plan' };
      if (badSteps !== undefined) payload.steps = badSteps;
      const res = await callProgress($, payload);
      const err = errorMessage(res as Record<string, unknown>);
      expect(err, label).toBeDefined();
      expect(err, label).toMatch(/steps.*1.*12/i);
    }
  });

  test('rejects invalid step items and names the 1-based step index', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const ok = { title: 'Valid step', status: 'done' };

    const cases: Array<[string, unknown[], RegExp]> = [
      ['null item', [null], /step 1.*title and status/i],
      ['array item', [['a', 'done']], /step 1.*title and status/i],
      ['missing status key', [{ title: 'Only title' }], /step 1.*title and status/i],
      ['missing title key', [{ status: 'pending' }], /step 1.*title and status/i],
      ['extra key', [ok, { title: 'Extra', status: 'pending', extra: true }], /step 2.*title and status/i],
      ['non-string step title', [{ title: 42, status: 'pending' }], /step 1.*title.*string/i],
      ['blank step title', [ok, { title: '   ', status: 'pending' }], /step 2.*title.*blank/i],
      ['newline control char', [{ title: 'Line\nBreak', status: 'pending' }], /step 1.*control/i],
      ['tab control char', [{ title: 'Tab\tChar', status: 'pending' }], /step 1.*control/i],
      ['null control char', [{ title: 'Null\x00Char', status: 'pending' }], /step 1.*control/i],
      ['esc control char', [{ title: 'Ansi\x1b[31m', status: 'pending' }], /step 1.*control/i],
      ['unicode Zl char', [{ title: 'Line\u2028Sep', status: 'pending' }], /step 1.*control/i],
      ['unicode Zp char', [{ title: 'Para\u2029Sep', status: 'pending' }], /step 1.*control/i],
      ['step title over 80 chars', [ok, { title: 'z'.repeat(81), status: 'pending' }], /step 2.*80/i],
      ['invalid status at step 3', [ok, ok, { title: 'Review', status: 'completed' }], /step 3.*status.*invalid/i],
      ['non-string status', [{ title: 'Review', status: 1 }], /step 1.*status.*invalid/i],
    ];

    for (const [label, steps, expected] of cases) {
      const res = await callProgress($, { title: 'Plan', steps });
      const err = errorMessage(res as Record<string, unknown>);
      expect(err, label).toBeDefined();
      expect(err, label).toMatch(expected);
    }
  });
});

describe('refract_progress module memory semantics', () => {
  test('replaces the stored list on valid calls and preserves it unchanged on invalid calls', async () => {
    const invoke = mountModuleDirectly();

    expect(getCoordinatorState()).toBeNull();

    const invalidFirst = await invoke({
      title: 'Plan',
      steps: [],
    });
    expect(errorMessage(invalidFirst)).toMatch(/steps.*1.*12/i);
    expect(getCoordinatorState()).toBeNull();

    const firstSteps = [
      { title: 'Read design', status: 'done' },
      { title: 'Implement tool', status: 'in_progress' },
      { title: 'Verify', status: 'pending' },
    ];
    const validFirst = await invoke({
      title: 'Phase 1',
      steps: firstSteps,
    });
    expect(validFirst.result).toBe('1/3, in_progress: Implement tool');

    const expectedFirst = {
      title: 'Phase 1',
      steps: [
        { title: 'Read design', status: 'done' },
        { title: 'Implement tool', status: 'in_progress' },
        { title: 'Verify', status: 'pending' },
      ],
    };
    expect(getCoordinatorState()).toEqual(expectedFirst);

    // Mutating caller input does not alter stored state.
    firstSteps[0]!.title = 'Mutated';
    firstSteps.push({ title: 'Injected', status: 'pending' });
    expect(getCoordinatorState()).toEqual(expectedFirst);

    // Invalid calls leave the stored list completely unchanged.
    for (const badInput of [
      { title: '   ', steps: [{ title: 'A', status: 'done' }] },
      { title: 'Phase 1', steps: [] },
      {
        title: 'Phase 1',
        steps: [
          { title: 'A', status: 'done' },
          { title: 'B', status: 'done' },
          { title: 'C', status: 'bogus' },
        ],
      },
      {
        title: 'Phase 1',
        steps: [{ title: 'A', status: 'done', extra: 1 }],
      },
    ]) {
      const badRes = await invoke(badInput);
      expect(errorMessage(badRes)).toBeDefined();
      expect(getCoordinatorState()).toEqual(expectedFirst);
    }

    // A subsequent valid call replaces the whole stored list.
    const validSecond = await invoke({
      title: 'Phase 2',
      steps: [{ title: 'Ship', status: 'done' }],
    });
    expect(validSecond.result).toBe('1/1, done');
    expect(getCoordinatorState()).toEqual({
      title: 'Phase 2',
      steps: [{ title: 'Ship', status: 'done' }],
    });
  });

  test('registers a refract_progress .catch fallback and no fallback that could run a Refract call twice', () => {
    let progressCatch: ((...args: unknown[]) => unknown) | undefined;
    let mcpCatch: ((...args: unknown[]) => unknown) | undefined;

    const fakeOn = (event: string, matcherOrHook: unknown) => {
      const matcher =
        typeof matcherOrHook === 'function' ? undefined : (matcherOrHook as Record<string, unknown>);
      return {
        catch: (handler: (...args: unknown[]) => unknown) => {
          if (event === 'tool.call' && matcher?.tool === TOOL_NAME) {
            progressCatch = handler;
          }
          if (event === 'tool.call' && matcher?.tool instanceof RegExp) {
            mcpCatch = handler;
          }
        },
      };
    };

    register(fakeOn as never, {} as never);

    expect(progressCatch).toBeDefined();
    expect(progressCatch!()).toEqual({ deny: 'refract_progress failed' });

    // The Refract hook awaits next once and catches its own errors, so a fallback would run the call again.
    expect(mcpCatch).toBeUndefined();
  });

  test('treats U+FEFF-only titles as valid like Python str.strip(), while rejecting Unicode whitespace', async ($, on) => {
    setupHarness(on);
    await startSession($);

    const bomRes = await callProgress($, {
      title: '\uFEFF',
      steps: [{ title: '\uFEFF', status: 'in_progress' }],
    });
    expect(errorMessage(bomRes as Record<string, unknown>)).toBeUndefined();
    expect(bomRes.result).toBe('0/1, in_progress: \uFEFF');

    const lines = paneRows(await renderPane($));
    expect(lines).toHaveLength(1);

    // Unicode space separators (Python str.strip() whitespace) stay rejected as blank.
    const zsRes = await callProgress($, {
      title: '\u00A0\u3000',
      steps: [{ title: 'Work', status: 'pending' }],
    });
    expect(errorMessage(zsRes as Record<string, unknown>)).toMatch(/title.*blank/i);
  });
});

describe('worker polling lifecycle', () => {
  test('resolves git root on session.start and polls the session directory outside Git', async ($, on) => {
    const { mcpCalls, processCalls, clock } = setupHarness(on, { gitRoot: null });
    await startSession($, '/tmp/not-a-repo');

    expect(processCalls).toEqual([
      { argv: ['git', 'rev-parse', '--show-toplevel'], init: { cwd: '/tmp/not-a-repo' } },
    ]);

    await callProgress($, {
      title: 'Outside Git',
      steps: [{ title: 'Wait', status: 'in_progress' }],
    });
    await $.tool.call({ tool: REFRACT_SUBMIT_TOOL, path: '/tmp/not-a-repo' } as never);

    await clock.advance(3_000);
    const lists = mcpCalls.filter((c) => c.tool === 'list');
    expect(lists.length).toBeGreaterThan(0);
    expect(lists.every((c) => c.args.path === '/tmp/not-a-repo')).toBe(true);
    expect(mcpCalls.filter((c) => c.tool === 'publish_progress').map((c) => c.args.path)).toEqual(['/tmp/not-a-repo']);
  });

  test('polls the session directory when git rev-parse rejects', async ($, on) => {
    const { mcpCalls, processCalls, clock } = setupHarness(on, { gitReject: true });
    await startSession($, '/tmp/no-git');

    expect(processCalls).toHaveLength(1);
    await callProgress($, {
      title: 'No Git binary',
      steps: [{ title: 'Wait', status: 'in_progress' }],
    });
    await clock.advance(3_000);
    const lists = mcpCalls.filter((c) => c.tool === 'list');
    expect(lists.length).toBeGreaterThan(0);
    expect(lists.every((c) => c.args.path === '/tmp/no-git')).toBe(true);
  });

  test('starts a single 3000 ms poll timer on refract_progress or Refract MCP tool calls and polls only list', async ($, on) => {
    const activeJobs = [
      {
        id: 'j1',
        agent: 'worker-implement',
        target_id: 'cc/sonnet',
        steps: { done: 2, total: 5, current: 'Write tests' },
      },
      {
        id: 'j2',
        agent: 'code-review',
        target_id: 'codex-high',
        steps: null,
      },
      {
        id: 'j3',
        agent: 'adviser',
        target_id: 'cc/opus',
        steps: { done: 1, total: 2, current: 'Check edge cases' },
      },
      {
        id: 'j4',
        agent: 'extra-worker',
        target_id: 'unused',
        steps: null,
      },
    ];
    const { mcpCalls, clock } = setupHarness(on, {
      gitRoot: '/work/refract',
      onMcpCall: () => jsonMcpResult({ active: activeJobs, recent: [], agents: [], profiles: {} }),
    });

    await startSession($, '/work/refract/subdir');

    // Non-Refract tools and idle renders do not start polling.
    await $.tool.call({ tool: 'Read', file_path: 'README.md' } as never);
    await renderPane($);
    await clock.advance(6_000);
    expect(mcpCalls).toHaveLength(0);

    // Calling a Refract MCP tool passes through and starts one 3000 ms timer.
    const submitRes = await $.tool.call({
      tool: REFRACT_SUBMIT_TOOL,
      path: '/work/refract',
    } as never);
    expect(submitRes.result).toBe(`passthrough:${REFRACT_SUBMIT_TOOL}`);

    // Calling refract_progress publishes once immediately and does not create a second poll timer.
    await callProgress($, {
      title: 'Phase 2',
      steps: [{ title: 'Implement polling', status: 'in_progress' }],
    });

    await clock.advance(2_999);
    expect(mcpCalls).toHaveLength(1);
    expect(mcpCalls[0]).toMatchObject({
      server: 'plugin_refract_refract',
      tool: 'publish_progress',
      args: { path: '/work/refract', title: 'Phase 2' },
    });

    await clock.advance(1);
    expect(mcpCalls).toHaveLength(2);
    expect(mcpCalls[1]).toEqual({
      server: 'plugin_refract_refract',
      tool: 'list',
      args: { path: '/work/refract' },
    });

    const lines = paneRows(await renderPane($));
    expect(lines).toHaveLength(5);
    expect(lines[0]).toContain('Phase 2');
    expect(lines[1]).toContain('worker-implement');
    expect(lines[1]).toContain('2/5');
    expect(lines[2]).toContain('code-review');
    expect(lines[2]).toContain('running');
    expect(lines[3]).toContain('adviser');
    expect(lines[4]).toContain('extra-worker');
  });

  test('cancels the timer when list has no active jobs and coordinator has no in_progress step, then restarts on next Refract call', async ($, on) => {
    let active: unknown[] = [];
    const { mcpCalls, clock } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active, recent: [], agents: [], profiles: {} }),
    });

    await startSession($);
    await callProgress($, {
      title: 'Phase 2',
      steps: [{ title: 'Work', status: 'in_progress' }],
    });

    // Empty active list but Coordinator still in_progress -> timer stays alive.
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(2);
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(3);

    // Coordinator marks all done; next tick sees no active jobs and no in_progress -> cancels timer.
    await callProgress($, {
      title: 'Phase 2',
      steps: [{ title: 'Work', status: 'done' }],
    });
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(5);

    await clock.advance(9_000);
    expect(mcpCalls).toHaveLength(5);

    // Next Refract MCP tool call restarts polling.
    active = [{ agent: 'code-review', target_id: 'cc/sonnet', steps: null }];
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(6);
  });

  test('keeps last rows on up to 2 failures, clears rows and stops timer on 3rd failure, and never draws error text', async ($, on) => {
    let mode: 'ok' | 'reject' | 'isError' | 'badJson' = 'ok';
    const { mcpCalls, clock } = setupHarness(on, {
      onMcpCall: () => {
        if (mode === 'ok') {
          return jsonMcpResult({
            active: [
              {
                agent: 'worker-implement',
                target_id: 'cc/sonnet',
                steps: { done: 1, total: 3, current: 'Edit hooks' },
              },
            ],
            recent: [],
            agents: [],
            profiles: {},
          });
        }
        if (mode === 'reject') {
          return { deny: 'SECRET_ERR_REJECT' };
        }
        if (mode === 'isError') {
          return {
            content: [{ type: 'text', text: 'SECRET_ERR_IS_ERROR' }],
            isError: true,
          };
        }
        return {
          content: [{ type: 'text', text: 'not json SECRET_ERR_TEXT' }],
          isError: false,
        };
      },
    });

    await startSession($);
    await callProgress($, {
      title: 'Phase 2',
      steps: [{ title: 'Monitor workers', status: 'in_progress' }],
    });

    // Initial success populates worker row alongside Coordinator row.
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(2);
    expect(paneRows(await renderPane($)).join('\n')).toContain('worker-implement');

    // Failure 1 (reject): keep last rows, no error text.
    mode = 'reject';
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(3);
    let text = paneRows(await renderPane($)).join('\n');
    expect(text).toContain('worker-implement');
    expect(text).not.toContain('SECRET_ERR');

    // Failure 2 (isError): still keep last rows, no error text.
    mode = 'isError';
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(4);
    text = paneRows(await renderPane($)).join('\n');
    expect(text).toContain('worker-implement');
    expect(text).not.toContain('SECRET_ERR');

    // A success resets the failure counter.
    mode = 'ok';
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(5);

    // Now 3 failures in a row: reject -> isError -> badJson.
    mode = 'reject';
    await clock.advance(3_000);
    mode = 'isError';
    await clock.advance(3_000);
    expect(paneRows(await renderPane($)).join('\n')).toContain('worker-implement');

    mode = 'badJson';
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(8);

    // 3rd consecutive failure clears worker rows (keeping Coordinator row) and cancels timer.
    const afterThree = paneRows(await renderPane($));
    expect(afterThree).toHaveLength(1);
    expect(afterThree[0]).toContain('Phase 2');
    expect(afterThree.join('\n')).not.toContain('worker-implement');
    expect(afterThree.join('\n')).not.toContain('SECRET_ERR');

    // Timer stays stopped across renders and clock advances even while Coordinator is in_progress,
    // until the next Refract tool call.
    await clock.advance(9_000);
    expect(mcpCalls).toHaveLength(8);

    // Next Refract tool call resets failure count and restarts polling.
    mode = 'ok';
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(9);
    expect(paneRows(await renderPane($)).join('\n')).toContain('worker-implement');
  });
  test('polls the project of the Refract tool call path after the session enters a worktree', async ($, on) => {
    const worktree = '/repo/.claude/worktrees/wt';
    const { mcpCalls, clock } = setupHarness(on, {
      gitRootForCwd: (cwd) => (typeof cwd === 'string' && cwd.startsWith(worktree) ? worktree : '/repo'),
      onMcpCall: (call) =>
        jsonMcpResult({
          active:
            call.args.path === '/repo'
              ? [{ agent: 'main-worker', target_id: 'cc/sonnet', steps: { done: 3, total: 5, current: 'Bundle' } }]
              : [{ agent: 'worktree-worker', target_id: 'cc/sonnet', steps: null }],
          recent: [],
          agents: [],
          profiles: {},
        }),
    });

    await startSession($, '/repo');
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    expect(mcpCalls.at(-1)?.args).toEqual({ path: '/repo' });
    expect(paneRows(await renderPane($)).join('\n')).toContain('main-worker');

    // EnterWorktree changes the directory without a new session.start.
    await $.tool.call({ tool: REFRACT_SUBMIT_TOOL, path: `${worktree}/server` } as never);
    await clock.advance(3_000);
    expect(mcpCalls.at(-1)?.args).toEqual({ path: worktree });
    const lines = paneRows(await renderPane($)).join('\n');
    expect(lines).toContain('worktree-worker');
    expect(lines).not.toContain('main-worker');
  });
});

describe('hot-reload restart', () => {
  test('restarts polling on the next terminal render after a reload stops the timer', async ($, on) => {
    const { mcpCalls, clock } = setupHarness(on, {
      onMcpCall: () =>
        jsonMcpResult({
          active: [{ agent: 'worker-implement', target_id: 'cc/sonnet', steps: null }],
          recent: [],
          agents: [],
          profiles: {},
        }),
    });

    await startSession($);
    await callProgress($, {
      title: 'Phase 2',
      steps: [{ title: 'Polling', status: 'in_progress' }],
    });

    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(2);

    // Simulate reload: session.start fires again and cancels the running timer.
    await startSession($);
    await clock.advance(6_000);
    expect(mcpCalls).toHaveLength(2);

    // Next pane render sees active rows and restarts the timer.
    await renderPane($);
    await clock.advance(3_000);
    expect(mcpCalls).toHaveLength(3);
  });

  test('restarts polling and restores rows on the next Refract tool call after module memory resets', async () => {
    let sessionStartHook: HookFn | undefined;
    let progressHook: HookFn | undefined;
    let mcpToolHook: HookFn | undefined;

    const mount = () => {
      sessionStartHook = undefined;
      progressHook = undefined;
      mcpToolHook = undefined;
      const fakeOn = (event: string, matcherOrHook: unknown, maybeHook?: unknown) => {
        const matcher =
          typeof matcherOrHook === 'function' ? undefined : (matcherOrHook as Record<string, unknown>);
        const hook = (typeof matcherOrHook === 'function' ? matcherOrHook : maybeHook) as HookFn;
        if (event === 'session.start') sessionStartHook = hook;
        if (event === 'tool.call' && matcher?.tool === TOOL_NAME) progressHook = hook;
        if (event === 'tool.call' && matcher?.tool instanceof RegExp) mcpToolHook = hook;
        return { catch: () => undefined };
      };
      register(fakeOn as never, {} as never);
    };

    const timers: Array<{ ms: number; fn: () => void; cancelled: boolean }> = [];
    const listCalls: Array<{ server: string; tool: string; args: unknown }> = [];
    const fakeDollar = {
      tool: { register: async () => ({ tool: TOOL_NAME }) },
      process: { run: async () => ({ exitCode: 0, stdout: '/repo\n', stderr: '' }) },
      clock: {
        now: async () => 1_000,
        after: (_ms: number, _fn: () => void) => ({ cancel: () => undefined }),
        every: (ms: number, fn: () => void) => {
          const entry = { ms, fn, cancelled: false };
          timers.push(entry);
          return {
            cancel: () => {
              entry.cancelled = true;
            },
          };
        },
      },
      mcp: {
        call: async (server: string, tool: string, args: unknown) => {
          listCalls.push({ server, tool, args });
          return jsonMcpResult({
            active: [{ agent: 'worker-implement', target_id: 'cc/sonnet', steps: null }],
          });
        },
      },
      ui: {
        invalidate: () => undefined,
      },
    };

    // Initial load.
    mount();
    await sessionStartHook!(fakeDollar, { cwd: '/repo', surface: 'terminal', isInteractive: true }, () => ({ cwd: '/repo' }));
    await progressHook!(fakeDollar, {
      tool: TOOL_NAME,
      tool_use_id: 'tu-1',
      title: 'Before reload',
      steps: [{ title: 'Build', status: 'in_progress' }],
    });
    expect(getCoordinatorState()?.title).toBe('Before reload');
    expect(timers).toHaveLength(1);

    // Hot reload resets module memory and drops the old timer.
    mount();
    expect(getCoordinatorState()).toBeNull();
    await sessionStartHook!(fakeDollar, { cwd: '/repo', surface: 'terminal', isInteractive: true }, () => ({ cwd: '/repo' }));

    // Next Refract tool call restarts the timer and restores rows on tick.
    await mcpToolHook!(fakeDollar, { tool: REFRACT_SUBMIT_TOOL, tool_use_id: 'tu-2' }, () => ({ result: 'ok' }));
    expect(timers).toHaveLength(2);
    expect(timers[1]?.ms).toBe(3_000);
    timers[1]!.fn();
    await Promise.resolve();
    expect(listCalls.filter((call) => call.tool === 'list')).toHaveLength(1);
  });
});

describe('elapsed time', () => {
  test('counts Coordinator elapsed from the first call, freezes it when finished, and restarts it on a new run', async ($, on) => {
    const { clock } = setupHarness(on, { startNow: 10_000 });
    await startSession($);

    await callProgress($, {
      title: 'Phase 2',
      steps: [
        { title: 'Build', status: 'done' },
        { title: 'Test', status: 'in_progress' },
      ],
    });
    await clock.advance(65_000);
    // A later update in the same run keeps the start time.
    await callProgress($, {
      title: 'Phase 2',
      steps: [
        { title: 'Build', status: 'done' },
        { title: 'Test', status: 'in_progress' },
      ],
    });
    expect(paneRows(await renderPane($))[0]).toContain('1 of 2 steps done · 1m05s elapsed');

    await callProgress($, {
      title: 'Phase 2',
      steps: [
        { title: 'Build', status: 'done' },
        { title: 'Test', status: 'done' },
      ],
    });
    await clock.advance(30_000);
    expect(paneRows(await renderPane($))[0]).toContain('2 of 2 steps done · 1m05s elapsed');

    await callProgress($, {
      title: 'Phase 3',
      steps: [{ title: 'Next', status: 'in_progress' }],
    });
    expect(paneRows(await renderPane($))[0]).toBe('◆ Coordinator steps · Phase 3 0 of 1 step done · 0s elapsed');
  });

  test('counts worker elapsed from created_at, including Python microsecond timestamps', async ($, on) => {
    const createdAt = new Date(Date.now() - 125_000).toISOString().replace('Z', '123+00:00');
    const { clock } = setupHarness(on, {
      onMcpCall: () =>
        jsonMcpResult({
          active: [
            { agent: 'worker-implement', target_id: 'cc/sonnet', created_at: createdAt, steps: null },
            { agent: 'code-review', target_id: 'cc/opus', created_at: 'not a date', steps: null },
          ],
          recent: [],
          agents: [],
          profiles: {},
        }),
    });

    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    const lines = paneRows(await renderPane($));
    expect(lines[0]).toMatch(/^● worker-implement cc\/sonnet {2}running 2m0[5-9]s$/);
    expect(lines[1]).toBe('● code-review cc/opus  running');
  });
});

describe('publish_progress forwarding', () => {
  test('calls publish_progress once per accepted list with resolved Git root and skips invalid input', async ($, on) => {
    const { mcpCalls } = setupHarness(on, { gitRoot: '/work/my-repo' });
    await startSession($, '/work/my-repo/packages/app');

    const badRes = await callProgress($, {
      title: '   ',
      steps: [{ title: 'Step 1', status: 'in_progress' }],
    });
    expect(errorMessage(badRes as Record<string, unknown>)).toBeTruthy();
    expect(mcpCalls.filter((c) => c.tool === 'publish_progress')).toHaveLength(0);

    const steps = [
      { title: 'Read files', status: 'done' },
      { title: 'Edit hook', status: 'in_progress' },
    ];
    const okRes = await callProgress($, { title: 'Phase 3', steps });
    expect(okRes.result).toBe('1/2, in_progress: Edit hook');

    const publishes = mcpCalls.filter((c) => c.tool === 'publish_progress');
    expect(publishes).toEqual([
      {
        server: 'plugin_refract_refract',
        tool: 'publish_progress',
        args: { path: '/work/my-repo', title: 'Phase 3', steps },
      },
    ]);
  });

  test('serializes publish_progress calls so one is in flight and latest queued list reaches daemon', async ($, on) => {
    const pendingResolvers: Array<(value: unknown) => void> = [];
    const { mcpCalls } = setupHarness(on, {
      gitRoot: '/repo',
      onMcpCall: (call) => {
        if (call.tool === 'publish_progress') {
          return new Promise((resolve) => {
            pendingResolvers.push(resolve);
          });
        }
        return jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} });
      },
    });
    await startSession($);

    await callProgress($, { title: 'First', steps: [{ title: 'S1', status: 'in_progress' }] });
    await callProgress($, { title: 'Second', steps: [{ title: 'S2', status: 'in_progress' }] });
    await callProgress($, { title: 'Third', steps: [{ title: 'S3', status: 'done' }] });

    const publishesBefore = mcpCalls.filter((c) => c.tool === 'publish_progress');
    expect(publishesBefore).toHaveLength(1);
    expect(publishesBefore[0]?.args.title).toBe('First');

    pendingResolvers[0]?.({ value: jsonMcpResult({ ok: true }) });
    await new Promise((resolve) => setTimeout(resolve, 10));

    const publishesAfter = mcpCalls.filter((c) => c.tool === 'publish_progress');
    expect(publishesAfter.at(-1)?.args.title).toBe('Third');
    expect(publishesAfter.length).toBeLessThanOrEqual(2);

    pendingResolvers[1]?.({ value: jsonMcpResult({ ok: true }) });
    await new Promise((resolve) => setTimeout(resolve, 10));
  });

});

describe('publish root', () => {
  test('keeps publishing to the session root after a Refract call in a linked worktree', async ($, on) => {
    const worktree = '/repo/.worktrees/x';
    const { mcpCalls, clock } = setupHarness(on, {
      gitRootForCwd: (cwd) => (typeof cwd === 'string' && cwd.startsWith(worktree) ? worktree : '/repo'),
      onMcpCall: () => jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} }),
    });
    await startSession($, '/repo');
    await callProgress($, { title: 'Plan', steps: [{ title: 'Phase 1', status: 'in_progress' }] });
    await $.tool.call({ tool: REFRACT_SUBMIT_TOOL, path: worktree } as never);
    await clock.advance(3_000);
    expect(mcpCalls.filter((c) => c.tool === 'list').at(-1)?.args).toEqual({ path: worktree });

    await callProgress($, { title: 'Plan', steps: [{ title: 'Phase 1', status: 'done' }] });
    const paths = mcpCalls.filter((c) => c.tool === 'publish_progress').map((c) => c.args.path);
    expect(paths).toEqual(['/repo', '/repo']);
  });

  test('publishes to the session directory when the session started outside Git', async ($, on) => {
    const { mcpCalls } = setupHarness(on, {
      gitRootForCwd: (cwd) => (typeof cwd === 'string' && cwd.startsWith('/repo') ? '/repo' : null),
      onMcpCall: () => jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} }),
    });
    await startSession($, '/outside');
    await callProgress($, { title: 'Plan', steps: [{ title: 'Phase 1', status: 'in_progress' }] });

    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo/server' } as never);
    await Promise.resolve();
    await callProgress($, { title: 'Plan', steps: [{ title: 'Phase 1', status: 'done' }] });
    const paths = mcpCalls.filter((c) => c.tool === 'publish_progress').map((c) => c.args.path);
    expect(paths).toEqual(['/outside', '/outside']);
  });
});

describe('publish root without session.start', () => {
  test('keeps publishing after module memory resets without a new session.start', async ($, on) => {
    const { mcpCalls } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} }),
    });
    await callProgress($, { title: 'Plan', steps: [{ title: 'Phase 1', status: 'in_progress' }] });
    await Promise.resolve();
    await callProgress($, { title: 'Plan', steps: [{ title: 'Phase 1', status: 'done' }] });
    await Promise.resolve();
    const paths = mcpCalls.filter((c) => c.tool === 'publish_progress').map((c) => c.args.path);
    expect(paths).toEqual(['/repo', '/repo']);
  });
});


describe('refract pane', () => {
  const JOB = { id: 'j1', agent: 'worker', target_id: 'codex', state: 'running', steps: null };
  const submitPayload = JSON.stringify({ job: { id: 'j1', agent: 'worker', state: 'queued' } });
  const flush = () => new Promise((resolve) => setTimeout(resolve, 10));


  test('opens once on the first Refract call', async ($, on) => {
    const { opened } = setupHarness(on);
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await flush();
    expect(opened).toEqual(['refract']);
  });

  test('never opens in a Refract worker session', async ($, on) => {
    const { opened } = setupHarness(on, { env: { REFRACT_JOB_ID: 'job-1' } });
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await flush();
    expect(opened).toEqual([]);
  });

  test('a pane the person closed stays closed at the next Refract call until /refract-pane', async ($, on) => {
    // The board as the engine stored it after a person closed the pane.
    const sets: unknown[] = [];
    on('state.get', () => ({ value: { version: 1, value: { shape: 'board-1', value: { entries: [], counts: {}, closed: true } } } }) as never);
    on('state.set', (_$, e) => {
      sets.push(e);
      return { value: { version: 2 } } as never;
    });
    const { opened } = setupHarness(on);
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await flush();
    expect(opened).toEqual([]);

    await $.command.run({ command: 'refract-pane', args: '' } as never);
    expect(opened).toEqual(['refract']);
    expect(JSON.stringify(sets)).toContain('"closed":false');
  });

  test('the ui.close hook stores a close by a person and ignores a close by a plugin', async () => {
    type Hook = (...args: unknown[]) => Promise<unknown>;
    let closeHook: Hook | undefined;
    const fakeOn = (event: string, matcher: unknown, hook?: unknown) => {
      if (event === 'ui.close') closeHook = hook as Hook;
      return { catch: () => undefined };
    };
    register(fakeOn as never, {} as never);
    const sets: unknown[] = [];
    const fake$ = {
      state: {
        get: async () => ({ value: { version: 0 } }),
        set: async (...args: unknown[]) => {
          sets.push(args);
          return { value: { version: 1 } };
        },
      },
    };
    await closeHook!(fake$, { id: 'refract', origin: { kind: 'plugin' } }, async () => undefined);
    await flush();
    expect(sets).toEqual([]);
    await closeHook!(fake$, { id: 'refract', origin: { kind: 'person' } }, async () => undefined);
    await flush();
    expect(JSON.stringify(sets)).toContain('"closed":true');
  });

  test('/refract-pane opens the pane and clears a stored close', async ($, on) => {
    const { opened } = setupHarness(on);
    await startSession($);
    const res = await $.command.run({ command: 'refract-pane', args: '' } as never);
    expect((res as { text?: string }).text).toBe('Refract pane opened.');
    expect(opened).toEqual(['refract']);
  });

  test('shows the job rows, reads the transcript pages of the newest job, and keeps the transcript out of state', async ($, on) => {
    const stateSets: unknown[] = [];
    on('state.set', (_$, e, next) => {
      stateSets.push(e);
      return next(e);
    });
    const { clock, fetched } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [JOB], recent: [], agents: [], profiles: {} }),
      toolResult: () => submitPayload,
      fetch: (url) =>
        url.endsWith('after=0')
          ? {
              status: 200,
              text: JSON.stringify({
                events: [
                  { kind: 'tool.started', entity_id: 't1', data: { tool: 'Bash', input: { command: 'uv run pytest -q' } } },
                  { kind: 'assistant.text.delta', data: { text: 'Hello' } },
                ],
                next: 2,
                has_more: true,
                available: true,
                terminal: false,
              }),
            }
          : {
              status: 200,
              text: JSON.stringify({
                events: [{ kind: 'tool.completed', entity_id: 't1', data: { status: 'completed' } }],
                next: 3,
                has_more: false,
                available: true,
                terminal: true,
              }),
            },
    });
    await startSession($);
    await $.tool.call({ tool: REFRACT_SUBMIT_TOOL, path: '/repo', agent: 'worker' } as never);
    await clock.advance(3_000);
    await renderPane($);
    await flush();

    const lines = extractRenderedLines(await renderPane($));
    expect(paneRows(await renderPane($))).toEqual(['● worker  codex  running']);
    expect(fetched).toEqual([
      'http://127.0.0.1:8765/dashboard/api/jobs/j1/output?after=0',
      'http://127.0.0.1:8765/dashboard/api/jobs/j1/output?after=2',
    ]);
    expect(lines).toContain('Transcript · worker j1 · 1 tool: 1 Bash');
    expect(lines).toContain('✓ Bash uv run pytest -q');
    expect(lines).toContain('Hello');
    // The job is terminal and its last page is read, so the reads stop.
    await clock.advance(5_000);
    expect(fetched).toHaveLength(2);

    const written = stateSets.map((set) => JSON.stringify(set));
    expect(written.some((set) => set.includes('"j1"') && set.includes('"worker"'))).toBe(true);
    expect(written.join('\n')).not.toContain('Hello');
  });

  test('folds a run of one tool into a group row that its toggle opens', async ($, on) => {
    const event = (kind: string, id: string, data: Record<string, unknown>) => ({ kind, entity_id: id, data });
    const { clock } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [JOB], recent: [], agents: [], profiles: {} }),
      fetch: () => ({
        status: 200,
        text: JSON.stringify({
          events: [
            event('tool.started', 't1', { tool: 'Read', input: { path: 'a.ts' } }),
            event('tool.completed', 't1', { status: 'completed' }),
            event('tool.started', 't2', { tool: 'Read', input: { path: 'b.ts' } }),
            event('tool.completed', 't2', { status: 'completed' }),
          ],
          next: 4,
          has_more: false,
          available: true,
          terminal: true,
        }),
      }),
    });
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    await renderPane($);
    await flush();

    const closed = await renderPane($);
    expect(extractRenderedLines(closed)).toContain('✓ Read ×2 · b.ts');
    expect(extractRenderedLines(closed)).not.toContain('  ✓ Read a.ts');
    await $.ui.press({ plugin: 'refract', key: 'toggle-1:t1' });
    const open = extractRenderedLines(await renderPane($));
    expect(open).toContain('  ✓ Read a.ts');
    expect(open).toContain('  ✓ Read b.ts');
  });

  test('shows the step bar, the result of a finished job, folded thinking, and the issues filter', async ($, on) => {
    const event = (kind: string, data: Record<string, unknown>, id = '') => ({ kind, entity_id: id, data });
    const { clock } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [{ ...JOB, steps: { done: 1, total: 3, current: 'Trace contracts' } }], recent: [], agents: [], profiles: {} }),
      fetch: () => ({
        status: 200,
        text: JSON.stringify({
          events: [
            event('assistant.reasoning.delta', { text: 'first' }),
            event('assistant.message.completed', {}),
            event('assistant.reasoning.delta', { text: 'second' }),
            event('tool.started', { tool: 'Bash', input: { command: 'false' } }, 't1'),
            event('tool.completed', { status: 'error' }, 't1'),
            event('file.changed', { path: 'a.py' }),
            event('assistant.text.delta', { text: 'All done' }),
          ],
          next: 7,
          has_more: false,
          available: true,
          terminal: true,
        }),
      }),
    });
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    await renderPane($);
    await flush();

    const tree = await renderPane($);
    // The terminal draws the step bar as a label row and a Box filled to the done share.
    expect(JSON.stringify(tree)).toContain('"width":"33%"');
    const lines = extractRenderedLines(tree);
    expect(lines).toContain('Trace contracts 1/3');
    expect(lines).toContain('Result: All done');
    expect(lines).toContain('… thinking ×2 · second');

    await $.ui.press({ plugin: 'refract', key: 'transcript-filter' });
    const filtered = await renderPane($);
    expect(JSON.stringify(filtered)).toContain('"label":"■ issues"');
    const issues = extractRenderedLines(filtered);
    expect(issues).toContain('✕ Bash false');
    expect(issues).toContain('✎ a.py');
    expect(issues).not.toContain('… thinking ×2 · second');
  });

  test('a 404 ends the transcript with a note', async ($, on) => {
    const { clock, fetched } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [JOB], recent: [], agents: [], profiles: {} }),
      fetch: () => ({ status: 404, text: '' }),
    });
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    await renderPane($);
    await flush();
    await clock.advance(5_000);
    expect(fetched).toHaveLength(1);
    expect(extractRenderedLines(await renderPane($))).toContain('Transcript no longer available');
  });

  test('reads no transcript when refract_url is not on loopback', { options: { refract_url: 'https://example.com/mcp' } }, async ($, on) => {
    const { clock, fetched } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [JOB], recent: [], agents: [], profiles: {} }),
    });
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    const lines = extractRenderedLines(await renderPane($));
    await flush();
    expect(lines).toContain('Transcripts do not show: neither refract_url nor ~/.refract/daemon.json gives a daemon address on this machine.');
    expect(lines).toContain(
      'To see them, run `refract serve` on this machine or set refract_url to a loopback address such as http://127.0.0.1:8765/mcp, then restart Claude Code.',
    );
    expect(fetched).toEqual([]);
  });

  test('reads the transcript from the daemon.json address when refract_url is remote', { options: { refract_url: 'https://example.com/mcp' } }, async ($, on) => {
    const helper = '/plugin/hooks/refract-daemon-base.py';
    const { clock, fetched, processCalls } = setupHarness(on, {
      onMcpCall: () => jsonMcpResult({ active: [JOB], recent: [], agents: [], profiles: {} }),
      processRun: (argv) => (argv[1] === helper ? { exitCode: 0, stdout: 'http://127.0.0.1:9000\n' } : undefined),
    });
    await startSession($);
    expect(processCalls.some((c) => c.argv[1] === helper)).toBe(true);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    await renderPane($);
    await flush();
    expect(fetched[0]).toBe('http://127.0.0.1:9000/dashboard/api/jobs/j1/output?after=0');
  });

  for (const [name, stdout] of [['prints nothing', ''], ['prints a remote address', 'http://example.com:8765\n']] as const) {
    test(`takes no transcript base from a helper that ${name}`, { options: { refract_url: 'https://example.com/mcp' } }, async ($, on) => {
      const { clock, fetched } = setupHarness(on, {
        onMcpCall: () => jsonMcpResult({ active: [JOB], recent: [], agents: [], profiles: {} }),
        processRun: (argv) => (argv[1] === '/plugin/hooks/refract-daemon-base.py' ? { exitCode: 0, stdout } : undefined),
      });
      await startSession($);
      await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
      await clock.advance(3_000);
      await renderPane($);
      await flush();
      expect(fetched).toEqual([]);
    });
  }

  test('draws the map as an Svg outside the terminal and says when there is no work', async ($, on) => {
    setupHarness(on);
    await startSession($);
    const desktop = (await renderPane($, { surface: 'desktop' })) as { children?: unknown[] };
    expect((desktop.children ?? []).flat()[0]).toMatchObject({ type: 'Svg' });
    expect(extractRenderedLines(await renderPane($))).toEqual(['No Refract work yet']);
  });
});

describe('plan board', () => {
  const boardTool = (name: string) => `mcp__plugin_refract_refract__${name}`;
  const flush = () => new Promise((resolve) => setTimeout(resolve, 10));
  const PHASES = [
    { number: 1, title: 'Store', status: 'done' },
    { number: 2, title: 'Tools', status: 'implementing' },
    { number: 3, title: 'Docs', status: 'todo' },
  ];
  type Post = { id: number; author_kind: string; author_job_id: string | null; mentions: string[] };
  const post = (id: number, author_kind: string, mentions: string[], author_job_id: string | null = null): Post => ({ id, author_kind, author_job_id, mentions });
  const boardRead = (posts: Post[], after: number, limit: number) => {
    const page = posts.filter((p) => p.id > after).slice(0, limit).map((p) => ({ ...p, phase: null, kind: 'note', body: 'untrusted text', created_at: '' }));
    return jsonMcpResult({
      board: { id: 'b1', slug: 'demo', status: 'ACTIVE', revision: 3, state: {}, phases: PHASES, claims: {} },
      checkpoints: [],
      posts: page,
      next_after: page.length > 0 ? page[page.length - 1]!.id : after,
      truncated: false,
      result_path: null,
    });
  };
  const boardSummary = JSON.stringify({ board: { id: 'b1', slug: 'demo', status: 'ACTIVE', revision: 3 } });

  test('shows the board phases after a board call, counts new Coordinator mentions, tags job rows, and clears the count on a board_read', async ($, on) => {
    const stateSets: unknown[] = [];
    on('state.set', (_$, e, next) => {
      stateSets.push(e);
      return next(e);
    });
    const posts = [post(1, 'job', ['role:coordinator'], 'aaaa1111bbbb')];
    const { mcpCalls, clock } = setupHarness(on, {
      onMcpCall: (call) =>
        call.tool === 'board_read'
          ? boardRead(posts, Number(call.args.after), Number(call.args.limit))
          : jsonMcpResult({ active: [{ id: 'j2', agent: 'worker', target_id: 'codex', state: 'running', steps: null, phase: 2 }], recent: [], agents: [], profiles: {} }),
      toolResult: (tool) => (tool.endsWith('board_write') || tool.endsWith('board_read') ? boardSummary : undefined),
    });
    await startSession($);
    await $.tool.call({ tool: boardTool('board_write'), path: '/repo', slug: 'demo', op: 'phase', data: { number: 2, status: 'implementing' }, expected_revision: 2 } as never);
    await flush();

    expect(mcpCalls.filter((c) => c.tool === 'board_read')[0]?.args).toEqual({ path: '/repo', slug: 'demo', after: 0, limit: 50 });
    let lines = extractRenderedLines(await renderPane($));
    expect(lines).toContain('▤ Plan board demo');
    expect(lines).toContain('1 of 3 phases done · revision 3');
    expect(lines).toContain('  ✓ 1 Store');
    expect(lines).toContain('  ● 2 Tools');
    expect(lines).toContain('  ○ 3 Docs');
    // The posts that were on the board at the first read are not new mentions.
    expect(lines.some((l) => l.includes('mention'))).toBe(false);

    posts.push(post(2, 'job', ['role:coordinator'], 'cccc2222dddd'), post(3, 'job', ['phase:2'], 'cccc2222dddd'), post(4, 'coordinator', ['all']), post(5, 'user', ['all']));
    await clock.advance(3_000);
    await flush();

    lines = extractRenderedLines(await renderPane($));
    expect(lines).toContain('  ! 2 mentions for the Coordinator');
    expect(lines.join('\n')).not.toContain('untrusted text');
    expect(paneRows(await renderPane($))).toContain('    └ worker · codex · running');
    const written = stateSets.map((set) => JSON.stringify(set)).join('\n');
    expect(written).toContain('board phase P2');
    expect(written).toContain('mention from job cccc2222');
    expect(written).toContain('mention from user');
    expect(written).not.toContain('mention from coordinator');
    expect(written).not.toContain('mention from job aaaa1111');

    await $.tool.call({ tool: boardTool('board_read'), path: '/repo', slug: 'demo' } as never);
    await flush();
    lines = extractRenderedLines(await renderPane($));
    expect(lines.some((l) => l.includes('mention'))).toBe(false);
  });

  test('counts new Coordinator mentions from board_read posts that are headers without a body', async ($, on) => {
    const header = (p: Post) => ({ ...p, phase: 2, kind: 'note', created_at: '', size_bytes: 14, first_line: 'untrusted text' });
    const posts = [post(1, 'job', ['role:coordinator'], 'aaaa1111bbbb')];
    const { clock } = setupHarness(on, {
      onMcpCall: (call) => {
        if (call.tool !== 'board_read') return jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} });
        const page = posts.filter((p) => p.id > Number(call.args.after)).map(header);
        return jsonMcpResult({
          board: { id: 'b1', slug: 'demo', status: 'ACTIVE', revision: 3, state: {}, phases: PHASES, claims: {} },
          checkpoints: [],
          posts: page,
          next_after: page.length > 0 ? page[page.length - 1]!.id : Number(call.args.after),
          truncated: false,
          result_path: null,
        });
      },
      toolResult: (tool) => (tool.endsWith('board_write') ? boardSummary : undefined),
    });
    await startSession($);
    await $.tool.call({ tool: boardTool('board_write'), path: '/repo', slug: 'demo', op: 'phase', data: { number: 2, status: 'implementing' }, expected_revision: 2 } as never);
    await flush();
    expect(extractRenderedLines(await renderPane($))).toContain('▤ Plan board demo');

    posts.push(post(2, 'job', ['role:coordinator'], 'cccc2222dddd'), post(3, 'user', ['all']));
    await clock.advance(3_000);
    await flush();

    const lines = extractRenderedLines(await renderPane($));
    expect(lines).toContain('  ! 2 mentions for the Coordinator');
    expect(lines.join('\n')).not.toContain('untrusted text');
  });

  test('ignores a failed board call and follows the board of a submit with a phase', async ($, on) => {
    const { mcpCalls } = setupHarness(on, {
      onMcpCall: (call) => (call.tool === 'board_read' ? boardRead([], Number(call.args.after), 50) : jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} })),
      toolResult: (tool) =>
        tool.endsWith('submit')
          ? JSON.stringify({ job: { id: 'j1', agent: 'worker', state: 'queued' } })
          : JSON.stringify({ error: { code: 'invalid_state', message: 'stale revision' } }),
    });
    await startSession($);
    await $.tool.call({ tool: boardTool('board_post'), path: '/repo', slug: 'demo', kind: 'prompt', body: 'x' } as never);
    await flush();
    expect(mcpCalls.filter((c) => c.tool === 'board_read')).toEqual([]);

    await $.tool.call({ tool: boardTool('submit'), path: '/repo', agent: 'worker', prompt: 'p', session: 'demo', phase: 1 } as never);
    await flush();
    expect(mcpCalls.filter((c) => c.tool === 'board_read').map((c) => c.args.slug)).toEqual(['demo']);
    expect(extractRenderedLines(await renderPane($))).toContain('▤ Plan board demo');
  });
});

describe('merged checklist', () => {
  const PLAN = {
    slug: 'demo',
    status: 'ACTIVE',
    revision: 6,
    mentions: 0,
    phases: [
      { number: 1, title: 'Store', status: 'implementing' },
      { number: 2, title: 'Tools', status: 'todo' },
      { number: 3, title: 'Docs', status: 'todo' },
    ],
  };
  const coordinator = (titles: string[]) => ({
    title: 'demo plan',
    elapsedMs: 0,
    steps: titles.map((title, i) => ({ title, status: (i === 0 ? 'in_progress' : 'pending') as 'in_progress' | 'pending' })),
  });

  test('draws one row for a step that names a phase, keeps other steps, and adds unnamed phases after the last phase row', () => {
    const items = mergeChecklist(coordinator(['Phase 1: Store', 'Phase 2: Tools', 'Final audit']), PLAN);
    expect(items?.map((i) => i.text)).toEqual(['  ● 1 Store', '  ○ 2 Tools', '  ○ 3 Docs', '  ○ Final audit']);
    expect(items?.map((i) => i.phase)).toEqual([1, 2, 3, null]);
    expect(items?.[0]?.status).toBe('active');
  });

  test('returns null when no step names a phase of the plan', () => {
    expect(mergeChecklist(coordinator(['Build', 'Phase 9: Missing']), PLAN)).toBeNull();
  });

  test('nests a job under its phase row and keeps a job without a shown phase in the flat list', async ($, on) => {
    const flush = () => new Promise((resolve) => setTimeout(resolve, 10));
    const { clock } = setupHarness(on, {
      onMcpCall: (call) =>
        call.tool === 'board_read'
          ? jsonMcpResult({
              board: { id: 'b1', slug: 'demo', status: 'ACTIVE', revision: 6, state: {}, phases: PLAN.phases, claims: {} },
              checkpoints: [],
              posts: [],
              next_after: 0,
              truncated: false,
              result_path: null,
            })
          : jsonMcpResult({
              active: [
                { id: 'j1', agent: 'worker', target_id: 'agy/gemini', state: 'running', steps: { done: 2, total: 5, current: 'Path policy' }, phase: 1 },
                { id: 'j2', agent: 'review', target_id: 'codex', state: 'running', steps: null, phase: null },
              ],
              recent: [],
              agents: [],
              profiles: {},
            }),
      toolResult: (tool) => (tool.endsWith('board_write') ? JSON.stringify({ board: { id: 'b1', slug: 'demo', status: 'ACTIVE', revision: 6 } }) : undefined),
    });
    await startSession($);
    await callProgress($, { title: 'demo plan', steps: [{ title: 'Phase 1: Store', status: 'in_progress' }, { title: 'Phase 2: Tools', status: 'pending' }, { title: 'Final audit', status: 'pending' }] });
    await $.tool.call({ tool: 'mcp__plugin_refract_refract__board_write', path: '/repo', slug: 'demo', op: 'phase', data: { number: 1, status: 'implementing' }, expected_revision: 5 } as never);
    await clock.advance(3_000);
    await flush();
    const lines = extractRenderedLines(await renderPane($));
    const at = (text: string) => lines.indexOf(text);
    expect(lines.filter((l) => l.startsWith('▤'))).toEqual([]);
    expect(at('◆ demo plan')).toBeGreaterThanOrEqual(0);
    expect(at('    └ worker · agy/gemini · step 2/5 Path policy')).toBe(at('  ● 1 Store') + 1);
    expect(at('  ○ 3 Docs')).toBeLessThan(at('  ○ Final audit'));
    expect(at('● review  codex  running')).toBeGreaterThan(at('  ○ Final audit'));
  });
});

describe('status block, finished rows, and freshness', () => {
  const flush = () => new Promise((resolve) => setTimeout(resolve, 10));
  const boardPayload = (board: Record<string, unknown>) =>
    jsonMcpResult({ board: { id: 'b1', slug: 'demo', revision: 7, claims: {}, ...board }, checkpoints: [], posts: [], next_after: 0, truncated: false, result_path: null });
  const boardSummary = JSON.stringify({ board: { id: 'b1', slug: 'demo', status: 'ACTIVE', revision: 7 } });
  const writeBoard = ($: TestEngine) =>
    $.tool.call({ tool: 'mcp__plugin_refract_refract__board_write', path: '/repo', slug: 'demo', op: 'phase', data: { number: 2 }, expected_revision: 6 } as never);

  test('shows the current phase, the running agent, and the blockers at the top, and drops an answered question', async ($, on) => {
    let answered = false;
    const { clock } = setupHarness(on, {
      onMcpCall: (call) =>
        call.tool === 'board_read'
          ? boardPayload({
              status: 'BLOCKED',
              state: { current_phase: 2, next_action: 'Ask the user which API version to keep' },
              phases: [
                { number: 1, title: 'Store', status: 'done' },
                { number: 2, title: 'Tools', status: 'blocked' },
                { number: 3, title: 'Docs', status: 'todo' },
              ],
            })
          : jsonMcpResult({
              active: [
                { id: 'j1abcdef99', agent: 'worker', target_id: 'codex', state: 'running', steps: { done: 2, total: 5, current: 'Path policy' }, phase: 2 },
                { id: 'j2', agent: 'review', target_id: 'cc/opus', state: 'queued', steps: null, phase: null },
              ],
              recent: [],
              agents: [],
              profiles: {},
            }),
      toolResult: (tool) => {
        if (tool.endsWith('board_write')) return boardSummary;
        if (tool.endsWith('wait')) {
          return JSON.stringify({
            job: { id: 'j1abcdef99', agent: 'worker', state: 'running' },
            pending_question: answered ? null : { question_id: 'q1', text: 'SECRET question text' },
          });
        }
        if (tool.endsWith('answer')) return JSON.stringify({ job: { id: 'j1abcdef99', agent: 'worker', state: 'running' } });
        return undefined;
      },
    });
    await startSession($);
    await writeBoard($);
    await $.tool.call({ tool: 'mcp__plugin_refract_refract__wait', path: '/repo', job_ids: ['j1abcdef99'] } as never);
    await clock.advance(3_000);
    await flush();

    let lines = extractRenderedLines(await renderPane($));
    expect(lines.slice(0, 8)).toEqual([
      'Now',
      'Phase    2 Tools · blocked',
      'Agent    worker on codex · phase 2 · step 2/5 Path policy',
      '         1 more not running',
      'Blocker  Plan board demo is BLOCKED · next action: Ask the user which API version to keep',
      '         Phase 2 Tools is blocked',
      '         worker j1abcdef asked a question that waits for an answer',
      'Updated 0s ago · job list checked every 3s',
    ]);
    expect(lines.join('\n')).not.toContain('SECRET');
    expect(lines).toContain('▤ Plan board demo · BLOCKED');
    expect(lines).toContain('Other active jobs');

    answered = true;
    await $.tool.call({ tool: 'mcp__plugin_refract_refract__answer', path: '/repo', job_id: 'j1abcdef99', answer: 'v2' } as never);
    await flush();
    lines = extractRenderedLines(await renderPane($));
    expect(lines.some((l) => l.includes('asked a question'))).toBe(false);
  });

  test('says when nothing blocks and when the board names no current phase', async ($, on) => {
    setupHarness(on, {
      onMcpCall: (call) =>
        call.tool === 'board_read'
          ? boardPayload({ status: 'ACTIVE', state: {}, phases: [{ number: 1, title: 'Store', status: 'todo' }] })
          : jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} }),
      toolResult: (tool) => (tool.endsWith('board_write') ? boardSummary : undefined),
    });
    await startSession($);
    await writeBoard($);
    await flush();
    const lines = extractRenderedLines(await renderPane($));
    expect(lines).toContain('Phase    Not set');
    expect(lines).toContain('Agent    None running');
    expect(lines).toContain('Blockers None reported');
  });

  test('labels both lists, spells out their counts, and folds finished rows into one row that its toggle opens', async ($, on) => {
    setupHarness(on, {
      onMcpCall: (call) =>
        call.tool === 'board_read'
          ? boardPayload({
              status: 'ACTIVE',
              state: { current_phase: 3 },
              phases: [
                { number: 1, title: 'Store', status: 'done' },
                { number: 2, title: 'Tools', status: 'done' },
                { number: 3, title: 'Docs', status: 'implementing' },
              ],
            })
          : jsonMcpResult({ active: [], recent: [], agents: [], profiles: {} }),
      toolResult: (tool) => (tool.endsWith('board_write') ? boardSummary : undefined),
    });
    await startSession($);
    await callProgress($, {
      title: 'Release',
      steps: [
        { title: 'Build', status: 'done' },
        { title: 'Lint', status: 'skipped' },
        { title: 'Ship', status: 'in_progress' },
      ],
    });
    await writeBoard($);
    await flush();

    const tree = await renderPane($);
    expect(JSON.stringify(tree)).toContain('"label":"▸"');
    const rows = paneRows(tree);
    expect(rows).toEqual([
      '◆ Coordinator steps · Release 1 of 3 steps done · 0s elapsed',
      '✓ 2 steps done or skipped',
      '▤ Plan board demo 2 of 3 phases done · revision 7',
      '✓ Phases 1 to 2 done',
    ]);
    let lines = extractRenderedLines(await renderPane($));
    expect(lines).toContain('Phase    3 Docs · implementing');
    expect(lines).toContain('Step     Ship');
    expect(lines).not.toContain('  ✓ 1 Store');

    await $.ui.press({ plugin: 'refract', key: 'done-phase-1' });
    lines = extractRenderedLines(await renderPane($));
    expect(lines).toContain('  ✓ 1 Store');
    expect(lines).toContain('  ✓ 2 Tools');
    expect(lines).not.toContain('  ✓ Build');
    expect(JSON.stringify(await renderPane($))).toContain('"label":"▾"');

    await $.ui.press({ plugin: 'refract', key: 'done-phase-1' });
    expect(extractRenderedLines(await renderPane($))).not.toContain('  ✓ 1 Store');
  });

  test('marks the job list stale when no poll answers for more than 2.5 intervals', async ($, on) => {
    let hang = false;
    const { clock } = setupHarness(on, {
      onMcpCall: () =>
        hang
          ? new Promise(() => undefined)
          : jsonMcpResult({ active: [{ id: 'j1', agent: 'worker', target_id: 'codex', state: 'running', steps: null }], recent: [], agents: [], profiles: {} }),
    });
    await startSession($);
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    expect(extractRenderedLines(await renderPane($))).toContain('Updated 0s ago · job list checked every 3s');

    hang = true;
    await clock.advance(6_000);
    expect(extractRenderedLines(await renderPane($))).toContain('Updated 6s ago · job list checked every 3s');
    await clock.advance(3_000);
    expect(extractRenderedLines(await renderPane($))).toContain('Stale: no update for 9s · job list checked every 3s');
  });

  test('shows the time of the last job list once the poll stops', async ($, on) => {
    const { clock } = setupHarness(on);
    await startSession($);
    await callProgress($, { title: 'Done plan', steps: [{ title: 'Ship', status: 'done' }] });
    await $.tool.call({ tool: REFRACT_LIST_TOOL, path: '/repo' } as never);
    await clock.advance(3_000);
    const lines = extractRenderedLines(await renderPane($));
    expect(lines.some((l) => /^Updated at \d\d:\d\d:\d\d · checks paused until the next Refract call$/.test(l))).toBe(true);
  });

  test('explains a lost daemon and how to bring it back', async ($, on) => {
    const { clock } = setupHarness(on, { onMcpCall: () => ({ deny: 'down' }) });
    await startSession($);
    await callProgress($, { title: 'Plan', steps: [{ title: 'Work', status: 'in_progress' }] });
    await clock.advance(9_000);
    const lines = extractRenderedLines(await renderPane($));
    expect(lines[0]).toBe('Refract daemon not reachable: repeated job polls failed, so job rows and the plan board stopped updating.');
    expect(lines[1]).toBe('Check it with `refract status` and start it with `refract serve`. The pane polls again at the next Refract tool call.');
  });
});
