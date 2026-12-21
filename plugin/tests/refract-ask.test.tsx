import { describe, expect, test } from 'claude-code/testing';
import { parseRelayAnswers } from '../hooks/pane/ask';
import { register } from '../hooks/pane/register';

declare function setTimeout(fn: (value?: unknown) => void, ms?: number): unknown;

type TestBodyArgs = Parameters<Extract<Parameters<typeof test>[1], (...args: never[]) => unknown>>;
type TestOn = TestBodyArgs[1];

void register;

const QUESTIONS = [
  {
    question: 'Which color?',
    header: 'Color',
    options: [
      { label: 'Red', description: 'Warm' },
      { label: 'Blue', description: 'Cool' },
    ],
    multiSelect: false,
  },
];

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

const relayLine = (answers: Record<string, string>) =>
  `${JSON.stringify({ hookSpecificOutput: { hookEventName: 'PreToolUse', permissionDecision: 'allow', updatedInput: { questions: QUESTIONS, answers } } })}\n`;

type RelayPlan = { stdout?: string; hold?: Promise<unknown> };

function setupAsk(on: TestOn, relay: RelayPlan, dialog: Promise<Record<string, string>>) {
  const spawned: { argv: readonly string[]; input?: string }[] = [];
  const ran: { argv: readonly string[]; stdin?: string }[] = [];
  let dialogCalls = 0;
  on('process.hookEnv', () => ({ value: { CLAUDE_PLUGIN_ROOT: '/plugin' } }) as never);
  on('session.id', () => ({ value: 'session-1' }) as never);
  on('process.run', (_$, e) => {
    ran.push({ argv: e.argv, stdin: (e.init as { stdin?: string } | undefined)?.stdin });
    return { value: { exitCode: 0, stdout: '', stderr: '', isStdoutTruncated: false, isStderrTruncated: false } } as never;
  });
  on('process.spawn', async function* (_$: unknown, e: { argv: readonly string[]; input?: string }) {
    spawned.push({ argv: e.argv, input: e.input });
    if (relay.hold) await relay.hold;
    if (relay.stdout) yield { stream: 'stdout' as const, text: relay.stdout };
    return { value: { code: 0, signal: null } };
  } as never);
  on('tool.call', async (_$, e) => {
    dialogCalls += 1;
    const answers = await dialog;
    return { result: { questions: (e as { questions?: unknown }).questions, answers } } as never;
  });
  return { spawned, ran, dialogCalls: () => dialogCalls };
}

async function settle(check: () => boolean): Promise<void> {
  for (let i = 0; i < 50 && !check(); i += 1) await new Promise((r) => setTimeout(r, 10));
}

describe('AskUserQuestion relay', () => {
  test('a remote answer returns while the terminal dialog is open', async ($, on) => {
    const dialog = deferred<Record<string, string>>();
    const { spawned, ran, dialogCalls } = setupAsk(on, { stdout: relayLine({ 'Which color?': 'Blue' }) }, dialog.promise);
    const res = (await $.tool.call({ tool: 'AskUserQuestion', questions: QUESTIONS } as never)) as Record<string, unknown>;
    expect((res.result as { answers: unknown }).answers).toEqual({ 'Which color?': 'Blue' });
    expect(dialogCalls()).toBe(1);
    expect(spawned).toHaveLength(1);
    expect(spawned[0]?.argv).toEqual(['python3', '/plugin/hooks/refract-ask-question.py']);
    expect(JSON.parse(spawned[0]?.input ?? '{}')).toEqual({ session_id: 'session-1', cwd: '', tool_input: { questions: QUESTIONS } });
    expect(ran.some((r) => r.argv[1] === '/plugin/hooks/refract-session-input.py')).toBe(false);
    dialog.resolve({});
  });

  test('a terminal answer wins and closes the remote question', async ($, on) => {
    const dialog = deferred<Record<string, string>>();
    const hold = deferred<unknown>();
    const { ran } = setupAsk(on, { hold: hold.promise }, dialog.promise);
    dialog.resolve({ 'Which color?': 'Red' });
    const res = (await $.tool.call({ tool: 'AskUserQuestion', questions: QUESTIONS } as never)) as Record<string, unknown>;
    expect((res.result as { answers: unknown }).answers).toEqual({ 'Which color?': 'Red' });
    const isClose = (r: { argv: readonly string[] }) => r.argv[1] === '/plugin/hooks/refract-session-input.py';
    await settle(() => ran.some(isClose));
    const close = ran.find(isClose);
    expect(close?.argv[0]).toBe('python3');
    expect(JSON.parse(close?.stdin ?? '{}')).toEqual({ session_id: 'session-1' });
    hold.resolve(undefined);
  });

  test('a relay with no answer leaves the terminal dialog to answer', async ($, on) => {
    const dialog = deferred<Record<string, string>>();
    setupAsk(on, { stdout: '' }, dialog.promise);
    const call = $.tool.call({ tool: 'AskUserQuestion', questions: QUESTIONS } as never);
    await new Promise((r) => setTimeout(r, 20));
    dialog.resolve({ 'Which color?': 'Red' });
    const res = (await call) as Record<string, unknown>;
    expect((res.result as { answers: unknown }).answers).toEqual({ 'Which color?': 'Red' });
  });
});

describe('parseRelayAnswers', () => {
  test('reads the answers of the last output line', () => {
    expect(parseRelayAnswers(relayLine({ 'Which color?': 'Blue' }))).toEqual({ 'Which color?': 'Blue' });
  });

  test('rejects empty, malformed, and non-string answers', () => {
    expect(parseRelayAnswers('')).toBeUndefined();
    expect(parseRelayAnswers('not json\n')).toBeUndefined();
    expect(parseRelayAnswers(relayLine({}))).toBeUndefined();
    expect(parseRelayAnswers(JSON.stringify({ hookSpecificOutput: { updatedInput: { answers: { a: 1 } } } }))).toBeUndefined();
  });
});
