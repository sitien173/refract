// Shows an AskUserQuestion call in the terminal, on the dashboard, and in Telegram at the same time.
// The first answer wins. The daemon token stays in the Python relay script, never in this module.
import type { EngineInterface, ToolCallResult } from 'claude-code'

import { quietly } from './board'

export const ASK_TOOL = 'AskUserQuestion'
const RELAY_SCRIPT = 'refract-ask-question.py'
const CLOSE_SCRIPT = 'refract-session-input.py'
const PROBE_TIMEOUT_MS = 5_000
const CLOSE_TIMEOUT_MS = 5_000

type Answers = Record<string, string>
type Relay = { answers: Promise<Answers | undefined>; stop: () => void }
type Next = (e: never) => Promise<ToolCallResult>
type Winner = { result: ToolCallResult } | { answers: Answers }

/** Picks `python3` when it runs, else `python`, as the command hooks do. */
export async function pythonCommand($: EngineInterface): Promise<string> {
  const probe = await quietly(() => $.process.run(['python3', '--version'], { timeoutMs: PROBE_TIMEOUT_MS }))
  return probe?.exitCode === 0 ? 'python3' : 'python'
}

/** Reads the answers from the relay script's output line, or undefined when it gave none. */
export function parseRelayAnswers(stdout: string): Answers | undefined {
  for (const line of stdout.split('\n').reverse()) {
    if (line.trim() === '') continue
    try {
      const answers = JSON.parse(line)?.hookSpecificOutput?.updatedInput?.answers
      if (answers === null || typeof answers !== 'object' || Array.isArray(answers)) return undefined
      const entries = Object.entries(answers as Record<string, unknown>)
      if (entries.length === 0 || !entries.every(([, value]) => typeof value === 'string')) return undefined
      return answers as Answers
    } catch {
      return undefined
    }
  }
  return undefined
}

/** Starts the relay script for `questions`, or returns undefined when it cannot start. */
async function startRelay($: EngineInterface, questions: unknown[], cwd: string | null): Promise<Relay | undefined> {
  const env = await $.process.hookEnv()
  const root = env.CLAUDE_PLUGIN_ROOT
  const session = await $.session.id()
  if (!root || !session) return undefined
  const python = await pythonCommand($)
  const script = (name: string): string => `${root}/hooks/${name}`
  const child = $.process.spawn({
    argv: [python, script(RELAY_SCRIPT)],
    env,
    input: JSON.stringify({ session_id: session, cwd: cwd ?? '', tool_input: { questions } }),
  })
  const answers = (async () => {
    let stdout = ''
    try {
      for await (const piece of child) if (piece.stream === 'stdout') stdout += piece.text
    } catch {
      return undefined
    }
    return parseRelayAnswers(stdout)
  })()
  const stop = (): void => {
    // Do not wait for the child: the close below ends its wait loop as well.
    void quietly(async () => {
      await child.return(undefined as never)
    })
    void quietly(() =>
      $.process.run([python, script(CLOSE_SCRIPT)], {
        env,
        stdin: JSON.stringify({ session_id: session }),
        timeoutMs: CLOSE_TIMEOUT_MS,
      }),
    )
  }
  return { answers, stop }
}

/**
 * Opens the terminal dialog through `next(e)` and relays the same questions to the daemon.
 * A remote answer returns the tool result and closes the dialog. A terminal answer closes the remote question.
 * When the relay cannot start, gives no answer, or times out, only the terminal dialog answers.
 */
export async function askEverywhere(
  $: EngineInterface,
  e: Record<string, unknown>,
  next: Next,
  cwd: string | null,
): Promise<ToolCallResult> {
  const questions = e.questions
  const relay = Array.isArray(questions) && questions.length > 0 ? await quietly(() => startRelay($, questions, cwd)) : undefined
  if (relay === undefined) return next(e as never)
  let remoteWon = false
  try {
    const local: Promise<Winner> = next(e as never).then((result): Winner => ({ result }))
    const remote: Promise<Winner> = relay.answers.then((answers): Winner | Promise<Winner> => (answers === undefined ? local : { answers }))
    const winner: Winner = await Promise.race([local, remote])
    if ('answers' in winner) {
      remoteWon = true
      return { result: { questions, answers: winner.answers } } as ToolCallResult
    }
    return winner.result
  } finally {
    if (!remoteWon) relay.stop()
  }
}
