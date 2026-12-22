// The Refract pane: the refract_progress tool, job and board polling, live transcripts, and the pane beside the chat.
// Ported from plugin/hooks/refract-progress.mjs; the pane follows lot-map (MIT, see LICENSE-lot-map).
import type { EngineInterface, Register } from 'claude-code'

import type { Status } from '../../types'
import { ASK_TOOL, askEverywhere, pythonCommand } from './ask'
import { begin, change, finishJob, quietly, readBoard, runningJobs, stationOfJob } from './board'
import { drawPane } from './pane'
import type { Coordinator, Plan, PlanPhase, Question, StepStatus, Worker } from './pane'
import { baseOf, setupFrom } from './setup'
import type { Setup } from './setup'
import { stationsOf } from './stations'
import { terminalBraille } from './terminal'
import type { Braille } from './terminal'
import { applyFailure, applyPage, emptyTranscript, outputUrl, parsePage } from './transcript'
import type { Transcript } from './transcript'

const TOOL_SHORT_NAME = 'refract_progress'
const TOOL_FULL_NAME = 'mcp__refract__refract_progress'
const REFRACT_MCP_SERVER = 'plugin_refract_refract'
const REFRACT_MCP_LIST_TOOL = 'list'
const REFRACT_MCP_PUBLISH_PROGRESS_TOOL = 'publish_progress'
const REFRACT_MCP_BOARD_READ_TOOL = 'board_read'
const REFRACT_MCP_TOOL_PATTERN = /^mcp__plugin_refract_refract__/

const PANE = 'refract'
const PANE_TITLE = 'Refract'
const COMMAND = 'refract-pane'

const MIN_STEPS = 1
const MAX_STEPS = 12
const MAX_TITLE_LENGTH = 80
const POLL_INTERVAL_MS = 3_000
const TRANSCRIPT_INTERVAL_MS = 1_000
/** Pages read in one transcript tick while the daemon says more wait. */
const PAGES_PER_TICK = 5
const MAX_CONSECUTIVE_FAILURES = 3
const MAX_WORKER_ROWS = 8
const MAX_QUESTIONS_SEEN = 64
/** Posts in one board_read page, and the pages one board refresh reads at most. */
const BOARD_PAGE = 50
const MAX_BOARD_PAGES = 10
const COORDINATOR_MENTIONS = new Set(['role:coordinator', 'all'])

const STEP_STATUSES = new Set(['pending', 'in_progress', 'done', 'skipped', 'failed'])
const TERMINAL_STATES = new Set(['succeeded', 'failed', 'cancelled', 'interrupted'])
const FORBIDDEN_TITLE_CHARS = /[\p{Cc}\p{Zl}\p{Zp}]/u
// Matches Python's str.strip() whitespace set (excludes U+FEFF unlike JS trim()).
const PYTHON_BLANK_PATTERN = /^[\p{Zs}\u0009-\u000D\u001C-\u001F\u0085\u2028\u2029]*$/u

const PROGRESS_TOOL_SPEC = {
  name: TOOL_SHORT_NAME,
  description: 'Update the Coordinator progress checklist with a heading and 1 to 12 steps. Send the full list on every call.',
  inputSchema: {
    type: 'object',
    properties: {
      title: { type: 'string', description: 'Non-blank heading, at most 80 characters.' },
      steps: {
        type: 'array',
        minItems: MIN_STEPS,
        maxItems: MAX_STEPS,
        items: {
          type: 'object',
          properties: {
            title: { type: 'string', description: 'Non-blank step title without control characters, at most 80 characters.' },
            status: { type: 'string', enum: ['pending', 'in_progress', 'done', 'skipped', 'failed'] },
          },
          required: ['title', 'status'],
          additionalProperties: false,
        },
      },
    },
    required: ['title', 'steps'],
    additionalProperties: false,
  },
}

type Step = { title: string; status: StepStatus }
type Progress = { title: string; steps: Step[] }
type Timer = { cancel: () => void }

let setup: Setup = setupFrom(undefined)
let braille: Braille | undefined
let inWorker = false
let paneAutoOpened = false
let coordinatorState: Progress | null = null
let coordinatorFinishedAt: number | null = null
let coordinatorStartedAt: number | null = null
let coordinatorVersion = 0
let workerRows: Worker[] = []
let daemonDown = false
let gitRoot: string | null = null
let gitRootResolved = false
let publishRoot: string | null = null
let sessionCwd: string | null = null
let lastToolPath: string | null = null
let rootSeq = 0
let pollTimer: Timer | null = null
let consecutiveFailures = 0
let pollInFlight = false
let publishInFlight = false
let pendingPublish: { root: string | null; state: Progress } | null = null
let publishGeneration = 0
let transcript: Transcript | undefined
let transcriptTimer: Timer | null = null
let transcriptInFlight = false
/** The tool groups the person opened in the transcript shown. */
let expandedGroups = new Set<string>()
let issuesOnly = false
let questionsSeen: string[] = []
/** Worker questions from wait results that have no answer yet, oldest first. */
let openQuestions: Question[] = []
/** When the last job list arrived: engine clock for its age, wall clock for the time shown once polling stops. */
let lastListAt: number | null = null
let lastListWall: number | null = null
/** The folded runs of finished checklist rows the person opened. */
let doneOpen = new Set<string>()
let planSlug: string | null = null
let plan: Plan | null = null
let postCursor: number | null = null
let boardInFlight = false
let boardSeq = 0

/** Returns a defensive copy of the current Coordinator progress list, or null. */
export function getCoordinatorState(): Progress | null {
  if (coordinatorState === null) return null
  return { title: coordinatorState.title, steps: coordinatorState.steps.map(step => ({ title: step.title, status: step.status })) }
}

function validateTitle(value: unknown, label: string): string | null {
  if (typeof value !== 'string') return `${label} must be a string`
  if (FORBIDDEN_TITLE_CHARS.test(value)) return `${label} must not contain control characters`
  if (PYTHON_BLANK_PATTERN.test(value)) return `${label} must not be blank`
  if (Array.from(value).length > MAX_TITLE_LENGTH) return `${label} must be at most ${MAX_TITLE_LENGTH} characters`
  return null
}

function validateStep(item: unknown, stepNumber: number): { error: string } | { value: Step } {
  if (item === null || typeof item !== 'object' || Array.isArray(item)) return { error: `step ${stepNumber} must have only title and status` }
  const keys = Object.keys(item)
  if (keys.length !== 2 || !Object.hasOwn(item, 'title') || !Object.hasOwn(item, 'status')) {
    return { error: `step ${stepNumber} must have only title and status` }
  }
  const record = item as Record<string, unknown>
  const titleError = validateTitle(record.title, `step ${stepNumber} title`)
  if (titleError !== null) return { error: titleError }
  if (typeof record.status !== 'string' || !STEP_STATUSES.has(record.status)) return { error: `step ${stepNumber} status is invalid` }
  return { value: { title: record.title as string, status: record.status as StepStatus } }
}

function validateProgressInput(input: Record<string, unknown>): { error: string } | { value: Progress } {
  const titleError = validateTitle(input?.title, 'title')
  if (titleError !== null) return { error: titleError }
  const rawSteps = input?.steps
  if (!Array.isArray(rawSteps) || rawSteps.length < MIN_STEPS || rawSteps.length > MAX_STEPS) {
    return { error: `steps must be a list of ${MIN_STEPS} to ${MAX_STEPS} items` }
  }
  const steps: Step[] = []
  for (let i = 0; i < rawSteps.length; i += 1) {
    const checked = validateStep(rawSteps[i], i + 1)
    if ('error' in checked) return { error: checked.error }
    steps.push(checked.value)
  }
  return { value: { title: input.title as string, steps } }
}

function formatProgressReply(steps: Step[]): string {
  const total = steps.length
  const done = steps.filter(step => step.status === 'done').length
  const active = steps.find(step => step.status === 'in_progress')
  if (active) return `${done}/${total}, in_progress: ${active.title}`
  const failed = steps.find(step => step.status === 'failed')
  if (failed) return `${done}/${total}, failed: ${failed.title}`
  const pending = steps.find(step => step.status === 'pending')
  if (pending) return `${done}/${total}, pending: ${pending.title}`
  const terminal = steps.every(step => step.status === 'skipped') ? 'skipped' : 'done'
  return `${done}/${total}, ${terminal}`
}

const hasInProgressCoordinatorStep = (): boolean => Boolean(coordinatorState?.steps?.some(step => step.status === 'in_progress'))
const isCoordinatorTerminal = (steps: Step[]): boolean => steps.every(step => step.status === 'done' || step.status === 'skipped')

function cancel(timer: Timer | null): void {
  try {
    timer?.cancel()
  } catch {
    // Best-effort cancellation.
  }
}

function stopPolling(): void {
  cancel(pollTimer)
  pollTimer = null
}

function stopTranscript(): void {
  cancel(transcriptTimer)
  transcriptTimer = null
}

function resetModuleState(): void {
  stopPolling()
  stopTranscript()
  coordinatorState = null
  coordinatorFinishedAt = null
  coordinatorStartedAt = null
  coordinatorVersion = 0
  workerRows = []
  daemonDown = false
  gitRoot = null
  gitRootResolved = false
  publishRoot = null
  sessionCwd = null
  lastToolPath = null
  rootSeq += 1
  consecutiveFailures = 0
  pollInFlight = false
  publishInFlight = false
  pendingPublish = null
  publishGeneration += 1
  transcript = undefined
  expandedGroups = new Set()
  issuesOnly = false
  transcriptInFlight = false
  questionsSeen = []
  openQuestions = []
  lastListAt = null
  lastListWall = null
  doneOpen = new Set()
  forgetBoard()
  inWorker = false
  paneAutoOpened = false
}

/** Drops the followed board, so a read in flight for it changes nothing. */
function forgetBoard(): void {
  planSlug = null
  plan = null
  postCursor = null
  boardSeq += 1
}

function safeInvalidate($: EngineInterface): void {
  try {
    const maybePromise = $.ui.invalidate('ui.render') as unknown
    if (maybePromise && typeof (maybePromise as Promise<unknown>).catch === 'function') (maybePromise as Promise<unknown>).catch(() => undefined)
  } catch {
    // Best-effort UI refresh.
  }
}

async function safeClockNow($: EngineInterface): Promise<number> {
  try {
    const value = await $.clock.now()
    if (typeof value === 'number' && Number.isFinite(value)) return value
  } catch {
    // Fall back to wall clock when $.clock.now is unavailable.
  }
  return Date.now()
}

/** Returns the Git root of cwd, or cwd itself outside Git, because Refract also runs projects that are not Git repositories. */
async function readGitRoot($: EngineInterface, cwd: string | null): Promise<string | null> {
  try {
    const res = await $.process.run(['git', 'rev-parse', '--show-toplevel'], cwd ? { cwd } : undefined)
    if (res && res.exitCode === 0 && typeof res.stdout === 'string') {
      const trimmed = res.stdout.replace(/[\r\n]+$/u, '')
      if (trimmed.length > 0) return trimmed
    }
  } catch {
    // Treat a failed git call as outside Git.
  }
  return cwd
}

async function resolveGitRoot($: EngineInterface, cwd: string | null): Promise<string | null> {
  gitRootResolved = true
  gitRoot = await readGitRoot($, cwd)
  publishRoot ??= gitRoot
  return gitRoot
}

/** Polls the project of a Refract tool call path. The session can change directory without a new session.start. */
async function followProjectPath($: EngineInterface, path: string): Promise<void> {
  const seq = ++rootSeq
  const root = await readGitRoot($, path)
  if (seq !== rootSeq || root === null || root === gitRoot) return
  stopPolling()
  gitRoot = root
  gitRootResolved = true
  publishRoot ??= root
  workerRows = []
  forgetBoard()
  safeInvalidate($)
  startPollTimer($)
}

function parseTimestamp(value: unknown): number | null {
  const ms = typeof value === 'string' ? Date.parse(value) : Number.NaN
  return Number.isFinite(ms) ? ms : null
}

function parseWorkerRow(item: unknown): Worker | null {
  if (item === null || typeof item !== 'object' || Array.isArray(item)) return null
  const row = item as Record<string, unknown>
  const agent = typeof row.agent === 'string' ? row.agent : ''
  const targetId = typeof row.target_id === 'string' ? row.target_id : ''
  if (!agent && !targetId) return null
  let steps: Worker['steps'] = null
  const raw = row.steps as Record<string, unknown> | null | undefined
  if (raw !== null && typeof raw === 'object' && !Array.isArray(raw) && typeof raw.done === 'number' && Number.isFinite(raw.done) && typeof raw.total === 'number' && Number.isFinite(raw.total) && raw.total > 0) {
    const total = Math.floor(raw.total)
    steps = { done: Math.min(total, Math.max(0, Math.floor(raw.done))), total, current: typeof raw.current === 'string' ? raw.current : null }
  }
  return {
    id: typeof row.id === 'string' ? row.id : '',
    agent,
    targetId,
    state: typeof row.state === 'string' ? row.state : 'running',
    steps,
    createdAtMs: parseTimestamp(row.created_at),
    phase: typeof row.phase === 'number' && Number.isInteger(row.phase) && row.phase >= 1 ? row.phase : null,
  }
}

/** The text of an MCP result as JSON, or undefined. */
function mcpJson(result: unknown): Record<string, unknown> | undefined {
  if (!result || typeof result !== 'object') return undefined
  const r = result as { isError?: unknown; content?: unknown }
  if (r.isError === true || !Array.isArray(r.content)) return undefined
  const text = r.content
    .filter((block): block is { type: 'text'; text: string } => !!block && typeof block === 'object' && (block as { type?: unknown }).type === 'text' && typeof (block as { text?: unknown }).text === 'string')
    .map(block => block.text)
    .join('')
  if (text.length === 0) return undefined
  try {
    const parsed = JSON.parse(text) as unknown
    return parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : undefined
  } catch {
    return undefined
  }
}

function parseList(result: unknown): { workers: Worker[]; activeIds: Set<string>; recent: Map<string, string> } | null {
  const parsed = mcpJson(result)
  if (parsed === undefined || !Array.isArray(parsed.active)) return null
  const workers: Worker[] = []
  const activeIds = new Set<string>()
  for (const item of parsed.active) {
    const id = isObject(item) ? (item as Record<string, unknown>).id : undefined
    if (typeof id === 'string') activeIds.add(id)
    if (workers.length >= MAX_WORKER_ROWS) continue
    const row = parseWorkerRow(item)
    if (row !== null) workers.push(row)
  }
  const recent = new Map<string, string>()
  if (Array.isArray(parsed.recent)) {
    for (const item of parsed.recent) {
      const row = item as Record<string, unknown> | null
      if (row && typeof row === 'object' && typeof row.id === 'string' && typeof row.state === 'string') recent.set(row.id, row.state)
    }
  }
  return { workers, activeIds, recent }
}

type BoardPost = { id: number; mentions: string[]; author: string }

function parsePhase(item: unknown): PlanPhase[] {
  if (item === null || typeof item !== 'object' || Array.isArray(item)) return []
  const row = item as Record<string, unknown>
  if (typeof row.number !== 'number') return []
  return [{ number: row.number, title: typeof row.title === 'string' ? row.title : '', status: typeof row.status === 'string' ? row.status : 'todo' }]
}

function parsePost(item: unknown): BoardPost[] {
  if (item === null || typeof item !== 'object' || Array.isArray(item)) return []
  const row = item as Record<string, unknown>
  if (typeof row.id !== 'number') return []
  const mentions = Array.isArray(row.mentions) ? row.mentions.filter((m): m is string => typeof m === 'string') : []
  const author = row.author_kind === 'job' && typeof row.author_job_id === 'string' ? `job ${row.author_job_id.slice(0, 8)}` : String(row.author_kind ?? '')
  return [{ id: row.id, mentions, author }]
}

/** One board_read page: the board without mention counts, its posts, and the cursor after them. A spilled page keeps the last phases. */
function parseBoardRead(result: unknown, after: number): { board: Omit<Plan, 'mentions'>; posts: BoardPost[]; nextAfter: number } | null {
  const parsed = mcpJson(result)
  const b = parsed?.board as Record<string, unknown> | undefined
  if (parsed === undefined || b === null || typeof b !== 'object' || typeof b.slug !== 'string') return null
  const posts = Array.isArray(parsed.posts) ? parsed.posts.flatMap(parsePost) : []
  const same = plan?.slug === b.slug ? plan : null
  // A spilled page carries no state, so the last next action and current phase of the same board stay.
  const state = isObject(b.state) ? (b.state as Record<string, unknown>) : undefined
  const nextAction = state === undefined ? (same?.nextAction ?? null) : typeof state.next_action === 'string' && state.next_action.trim() !== '' ? state.next_action : null
  const current = state?.current_phase
  const currentPhase = state === undefined ? (same?.currentPhase ?? null) : typeof current === 'number' && Number.isInteger(current) && current >= 1 ? current : null
  return {
    board: {
      slug: b.slug,
      status: typeof b.status === 'string' ? b.status : '',
      revision: typeof b.revision === 'number' ? b.revision : 0,
      phases: Array.isArray(b.phases) ? b.phases.flatMap(parsePhase) : (same?.phases ?? []),
      nextAction,
      currentPhase,
    },
    posts,
    // A spilled page drops trailing posts, so the cursor follows the last post the page holds.
    nextAfter: posts.length > 0 ? (posts[posts.length - 1] as BoardPost).id : typeof parsed.next_after === 'number' ? parsed.next_after : after,
  }
}

const mentionsCoordinator = (post: BoardPost): boolean => post.author !== 'coordinator' && post.mentions.some(m => COORDINATOR_MENTIONS.has(m))

/** Reads the followed board: its phases, and new posts that mention the Coordinator. The first read of a board only moves the cursor. */
async function refreshBoard($: EngineInterface): Promise<void> {
  const slug = planSlug
  const root = gitRoot
  if (boardInFlight || slug === null || root === null) return
  boardInFlight = true
  const seq = boardSeq
  try {
    const silent = postCursor === null
    let after = postCursor ?? 0
    for (let page = 0; page < MAX_BOARD_PAGES; page += 1) {
      const read = parseBoardRead(await $.mcp.call(REFRACT_MCP_SERVER, REFRACT_MCP_BOARD_READ_TOOL, { path: root, slug, after, limit: BOARD_PAGE }), after)
      if (seq !== boardSeq || read === null) return
      const fresh = silent ? [] : read.posts.filter(post => post.id > after && mentionsCoordinator(post))
      plan = { ...read.board, mentions: (plan?.slug === slug ? plan.mentions : 0) + fresh.length }
      after = Math.max(after, read.nextAfter)
      postCursor = after
      for (const post of fresh) await begin($, { station: 'you', label: `mention from ${post.author}`, from: 'inbound', status: 'ok' })
      safeInvalidate($)
      if (read.posts.length < BOARD_PAGE) break
    }
  } catch {
    // A failed board read keeps the last board and never counts as a poll failure.
  } finally {
    boardInFlight = false
  }
}

/** Follows the board of a slug; a new slug starts from no board and no cursor. */
function followBoard($: EngineInterface, slug: string): void {
  if (slug !== planSlug) {
    forgetBoard()
    planSlug = slug
  }
  void refreshBoard($)
}

function statusOfState(state: string): Status {
  if (state === 'succeeded') return 'ok'
  if (state === 'cancelled') return 'block'
  return 'err'
}

/** Jobs the map shows as running that list no longer reports as active end with the state list reports. */
async function settleJobs($: EngineInterface, workers: Worker[], recent: Map<string, string>): Promise<void> {
  const board = await quietly(() => readBoard($))
  if (board === undefined) return
  const active = new Set(workers.map(w => w.id))
  for (const job of runningJobs(board)) {
    if (active.has(job)) continue
    const state = recent.get(job)
    if (state !== undefined && TERMINAL_STATES.has(state)) await finishJob($, job, statusOfState(state))
  }
}

function handlePollFailure($: EngineInterface, activeTimer: Timer | null): void {
  if (pollTimer !== activeTimer) return
  consecutiveFailures += 1
  if (consecutiveFailures >= MAX_CONSECUTIVE_FAILURES) {
    workerRows = []
    daemonDown = true
    stopPolling()
  }
  // A redraw updates the age of the last job list, so a failed poll can show the data as stale.
  safeInvalidate($)
}

async function pollOnce($: EngineInterface, activeTimer: Timer | null): Promise<void> {
  if (pollInFlight || pollTimer !== activeTimer || gitRoot === null) return
  pollInFlight = true
  try {
    const result = await $.mcp.call(REFRACT_MCP_SERVER, REFRACT_MCP_LIST_TOOL, { path: gitRoot })
    if (pollTimer !== activeTimer) return
    const parsed = parseList(result)
    if (parsed === null) {
      handlePollFailure($, activeTimer)
      return
    }
    consecutiveFailures = 0
    daemonDown = false
    workerRows = parsed.workers
    lastListAt = await safeClockNow($)
    lastListWall = Date.now()
    openQuestions = openQuestions.filter(q => parsed.activeIds.has(q.job))
    await settleJobs($, parsed.workers, parsed.recent)
    safeInvalidate($)
    await refreshBoard($)
    if (workerRows.length === 0 && !hasInProgressCoordinatorStep()) stopPolling()
  } catch {
    handlePollFailure($, activeTimer)
  } finally {
    pollInFlight = false
  }
}

function startPollTimer($: EngineInterface): void {
  if (pollTimer !== null || gitRoot === null) return
  try {
    let timer: Timer | null = null
    timer = $.clock.every(POLL_INTERVAL_MS, () => {
      // A poll still in flight skips this tick; the redraw keeps the age of the job list current.
      if (pollInFlight) safeInvalidate($)
      void pollOnce($, timer)
    })
    pollTimer = timer
  } catch {
    pollTimer = null
  }
}

const copyProgressState = (state: Progress): Progress => ({ title: state.title, steps: state.steps.map(step => ({ title: step.title, status: step.status })) })

async function drainPublish($: EngineInterface): Promise<void> {
  if (publishInFlight) return
  publishInFlight = true
  const gen = publishGeneration
  try {
    while (pendingPublish !== null && gen === publishGeneration) {
      const nextItem: { root: string | null; state: Progress } = pendingPublish
      pendingPublish = null
      try {
        const targetRoot = nextItem.root ?? (await resolveGitRoot($, sessionCwd))
        if (gen !== publishGeneration || targetRoot === null) continue
        await $.mcp.call(REFRACT_MCP_SERVER, REFRACT_MCP_PUBLISH_PROGRESS_TOOL, { path: targetRoot, title: nextItem.state.title, steps: nextItem.state.steps })
      } catch {
        // A failed or rejected publish never changes the reply or the pane.
      }
    }
  } finally {
    if (gen === publishGeneration) publishInFlight = false
  }
}

function enqueuePublish($: EngineInterface, root: string | null, state: Progress): void {
  if (gitRootResolved && root === null) return
  pendingPublish = { root, state: copyProgressState(state) }
  void drainPublish($)
}

function ensurePolling($: EngineInterface): void {
  if (pollTimer !== null) return
  if (gitRootResolved) {
    startPollTimer($)
    return
  }
  void resolveGitRoot($, sessionCwd).then(() => {
    startPollTimer($)
  })
}

async function updateCoordinatorSchedule($: EngineInterface, steps: Step[], version: number): Promise<void> {
  if (!isCoordinatorTerminal(steps)) {
    coordinatorFinishedAt = null
    return
  }
  const now = await safeClockNow($)
  if (version !== coordinatorVersion) return
  coordinatorFinishedAt = now
}

// ---- the pane -----------------------------------------------------------------------------------

/** Opens the pane once per module run at the first Refract call, unless this session is a worker job or the person closed it. */
function autoOpen($: EngineInterface): void {
  if (inWorker || paneAutoOpened) return
  paneAutoOpened = true
  void quietly(async () => {
    const board = await readBoard($)
    if (board.closed === true) return
    await $.ui.open({ id: PANE, title: PANE_TITLE })
  })
}

async function transcriptTick($: EngineInterface, activeTimer: Timer | null): Promise<void> {
  const base = setup.base
  if (transcriptInFlight || transcriptTimer !== activeTimer || transcript === undefined || base === undefined) return
  transcriptInFlight = true
  try {
    for (let page = 0; page < PAGES_PER_TICK; page += 1) {
      const current: Transcript | undefined = transcript
      if (current === undefined || current.done) break
      let next: Transcript
      let hasMore = false
      try {
        const res = await $.http.fetch(outputUrl(base, current.job, current.next), { timeoutMs: 5_000 })
        const parsed = res.ok ? parsePage(res.text) : undefined
        if (parsed !== undefined) {
          next = applyPage(current, parsed)
          hasMore = parsed.hasMore
        } else {
          next = applyFailure(current, res.status)
        }
      } catch {
        next = applyFailure(current, undefined)
      }
      if (transcriptTimer !== activeTimer || transcript?.job !== current.job) return
      transcript = next
      safeInvalidate($)
      if (!hasMore) break
    }
    if (transcript?.done) stopTranscript()
  } finally {
    transcriptInFlight = false
  }
}

/** The transcript base from ~/.refract/daemon.json, read by a helper script that prints no token. */
async function localDaemonBase($: EngineInterface): Promise<string | undefined> {
  const env = await $.process.hookEnv()
  const root = env.CLAUDE_PLUGIN_ROOT
  if (!root) return undefined
  const python = await pythonCommand($)
  const ran = await $.process.run([python, `${root}/hooks/refract-daemon-base.py`], { env, timeoutMs: 5_000 })
  const printed = ran.stdout.trim()
  // baseOf reads an empty value as the default URL, so an empty output is no base.
  return ran.exitCode === 0 && printed !== '' ? baseOf(printed) : undefined
}

/** Follows a job's transcript: a new job starts a new transcript, a finished one stops the reads. */
function followTranscript($: EngineInterface, job: string | undefined): void {
  if (setup.base === undefined || job === undefined) {
    stopTranscript()
    return
  }
  if (transcript === undefined || transcript.job !== job) {
    stopTranscript()
    transcript = emptyTranscript(job)
    expandedGroups = new Set()
  }
  if (transcript.done || transcriptTimer !== null) return
  try {
    let timer: Timer | null = null
    timer = $.clock.every(TRANSCRIPT_INTERVAL_MS, () => {
      void transcriptTick($, timer)
    })
    transcriptTimer = timer
    void transcriptTick($, timer)
  } catch {
    transcriptTimer = null
  }
}

/** The job the transcript follows: the one the person chose while it is known, else the newest active job, else the last one followed. */
function selectedJob(chosen: string | undefined): string | undefined {
  const known = (id: string | undefined): boolean => id !== undefined && (workerRows.some(w => w.id === id) || transcript?.job === id)
  if (known(chosen)) return chosen
  const newest = [...workerRows].filter(w => w.id !== '').sort((a, b) => (b.createdAtMs ?? 0) - (a.createdAtMs ?? 0))[0]
  return newest?.id ?? transcript?.job
}

const isObject = (value: unknown): boolean => value !== null && typeof value === 'object' && !Array.isArray(value)
type Has = (o: Record<string, unknown>) => boolean

/** The JSON a Refract tool answered with, wherever the tool.call result holds it. has tells the payload from its wrappers. */
function payloadOf(value: unknown, has: Has = o => isObject(o.job), depth = 0): Record<string, unknown> | undefined {
  if (depth > 4 || value === null || value === undefined) return undefined
  if (typeof value === 'string') {
    try {
      return payloadOf(JSON.parse(value), has, depth + 1)
    } catch {
      return undefined
    }
  }
  if (Array.isArray(value)) {
    const text = value
      .filter(b => b !== null && typeof b === 'object' && (b as { type?: unknown }).type === 'text' && typeof (b as { text?: unknown }).text === 'string')
      .map(b => (b as { text: string }).text)
      .join('')
    return text ? payloadOf(text, has, depth + 1) : undefined
  }
  if (typeof value !== 'object') return undefined
  const o = value as Record<string, unknown>
  if (has(o)) return o
  if (o.structuredContent !== null && typeof o.structuredContent === 'object') return payloadOf(o.structuredContent, has, depth + 1)
  for (const key of ['result', 'content', 'text']) {
    if (key in o) {
      const found = payloadOf(o[key], has, depth + 1)
      if (found !== undefined) return found
    }
  }
  return undefined
}

/** How a successful answer of each board tool looks; an error answer has none of these keys. */
const BOARD_RESULTS: Record<string, Has> = {
  board_read: o => isObject(o.board),
  board_write: o => isObject(o.board),
  board_post: o => isObject(o.post),
  checkpoint: o => isObject(o.checkpoint) || Array.isArray(o.changed) || Array.isArray(o.written),
}

/** Follows the board of a successful board call. A Coordinator read clears the mention count; a write, post, or checkpoint goes on the map. */
async function noteBoardCall($: EngineInterface, name: string, e: Record<string, unknown>, result: unknown): Promise<void> {
  const slug = typeof e.slug === 'string' ? e.slug : ''
  const has = BOARD_RESULTS[name]
  if (slug === '' || has === undefined || payloadOf(result, has) === undefined) return
  if (name === 'board_read') {
    if (slug === planSlug && plan !== null) plan = { ...plan, mentions: 0 }
    followBoard($, slug)
    return
  }
  const data = isObject(e.data) ? (e.data as Record<string, unknown>) : {}
  const op = typeof e.op === 'string' ? e.op : ''
  const number = name === 'board_write' ? (data.number ?? data.phase) : e.phase
  const phase = typeof number === 'number' ? ` P${number}` : ''
  const what = name === 'board_write' ? `board ${op}` : name === 'board_post' ? `post ${String(e.kind ?? '')}` : `checkpoint ${op}`
  const station = name === 'board_write' && op === 'create' ? 'plan' : 'execute'
  await begin($, { station, label: `${what}${phase}`, status: 'ok', uncounted: true })
  followBoard($, slug)
}

/** Drops the open question of a job once it is answered, ends, or a wait shows none. */
function forgetQuestion($: EngineInterface, job: string): void {
  if (!openQuestions.some(q => q.job === job)) return
  openQuestions = openQuestions.filter(q => q.job !== job)
  safeInvalidate($)
}

/** Puts a Refract tool call on the map: a submit goes out to its agent and gate, a question comes in to You, a board call goes to Plan or Execute. */
async function noteCall($: EngineInterface, e: Record<string, unknown>, result: unknown): Promise<void> {
  const name = String(e.tool ?? '').replace(REFRACT_MCP_TOOL_PATTERN, '')
  if (Object.hasOwn(BOARD_RESULTS, name)) return noteBoardCall($, name, e, result)
  if (name !== 'submit' && name !== 'wait' && name !== 'answer') return
  const payload = payloadOf(result)
  const job = payload?.job as Record<string, unknown> | undefined
  const id = typeof job?.id === 'string' ? job.id : undefined
  if (id === undefined) return
  const agent = typeof job?.agent === 'string' ? job.agent : typeof e.agent === 'string' ? e.agent : ''
  const label = `${agent || 'job'} ${id.slice(0, 8)}`
  if (name === 'submit') {
    const { agent: station, gate } = stationsOf(agent)
    await begin($, { station, label, job: id })
    if (gate !== undefined) await begin($, { station: gate, label, job: id })
    if (typeof e.phase === 'number' && typeof e.session === 'string' && e.session !== '') followBoard($, e.session)
    return
  }
  if (name === 'answer') {
    forgetQuestion($, id)
    const board = await readBoard($)
    await begin($, { station: stationOfJob(board, id) ?? stationsOf(agent).agent, label: `answer to ${label}`, status: 'ok' })
    return
  }
  const question = payload?.pending_question as Record<string, unknown> | null | undefined
  const questionId = question && typeof question === 'object' ? String(question.question_id ?? '') : ''
  if (questionId !== '' && !questionsSeen.includes(questionId)) {
    questionsSeen = [...questionsSeen, questionId].slice(-MAX_QUESTIONS_SEEN)
    await begin($, { station: 'you', label: `question from ${label}`, from: 'inbound', status: 'ok' })
  }
  const state = typeof job?.state === 'string' ? job.state : ''
  if (questionId !== '' && !TERMINAL_STATES.has(state)) {
    if (!openQuestions.some(q => q.job === id)) openQuestions = [...openQuestions, { job: id, agent }]
    safeInvalidate($)
  } else forgetQuestion($, id)
  if (TERMINAL_STATES.has(state)) await finishJob($, id, statusOfState(state))
}

/** Registers the refract_progress tool, worker polling, live transcripts, and the Refract pane. */
export const register: Register = (on, options) => {
  resetModuleState()
  setup = setupFrom(options)
  braille = terminalBraille(setup)

  on('session.start', async ($, e, next) => {
    stopPolling()
    const prevRoot = gitRoot
    sessionCwd = typeof e?.cwd === 'string' && e.cwd.length > 0 ? e.cwd : null
    lastToolPath = sessionCwd
    rootSeq += 1
    await $.tool.register(PROGRESS_TOOL_SPEC).catch(() => undefined)
    await quietly(() => $.command.register({ name: COMMAND, description: 'Open the Refract pane' }))
    const jobId = await quietly(() => $.env.get('REFRACT_JOB_ID'))
    inWorker = typeof jobId === 'string' && jobId.length > 0
    // A remote refract_url gives no transcript base: read the local daemon address instead.
    if (setup.base === undefined && !inWorker) {
      const base = await quietly(() => localDaemonBase($))
      if (base !== undefined) setup = { ...setup, base }
    }
    publishRoot = await resolveGitRoot($, sessionCwd)
    if (prevRoot !== null && gitRoot !== prevRoot) {
      workerRows = []
      forgetBoard()
    }
    return next(e)
  })

  on('tool.call', { tool: TOOL_FULL_NAME }, async ($, e) => {
    const checked = validateProgressInput(e as unknown as Record<string, unknown>)
    if ('error' in checked) return { deny: checked.error }
    if (coordinatorState === null || coordinatorFinishedAt !== null) coordinatorStartedAt = await safeClockNow($)
    coordinatorState = checked.value
    coordinatorVersion += 1
    await updateCoordinatorSchedule($, coordinatorState.steps, coordinatorVersion)
    enqueuePublish($, publishRoot, coordinatorState)
    consecutiveFailures = 0
    ensurePolling($)
    autoOpen($)
    safeInvalidate($)
    return { result: formatProgressReply(coordinatorState.steps) }
  }).catch(() => ({ deny: 'refract_progress failed' }))

  on('tool.call', { tool: REFRACT_MCP_TOOL_PATTERN }, async ($, e, next) => {
    const input = e as unknown as Record<string, unknown>
    try {
      consecutiveFailures = 0
      ensurePolling($)
      autoOpen($)
      if (typeof input.path === 'string' && input.path.length > 0 && input.path !== lastToolPath) {
        lastToolPath = input.path
        void followProjectPath($, input.path)
      }
    } catch {
      // A polling trigger must never block a Refract tool call.
    }
    const result = await next(e)
    void quietly(() => noteCall($, input, result))
    return result
  })

  on('tool.call', { tool: ASK_TOOL }, async ($, e, next) =>
    inWorker ? next(e) : askEverywhere($, e as unknown as Record<string, unknown>, next as never, sessionCwd),
  )

  on('command.run', { command: COMMAND }, async $ => {
    await quietly(() => change($, b => ({ ...b, closed: false })))
    const opened = await $.ui.open({ id: PANE, title: PANE_TITLE })
    return { text: opened.isPlaced ? 'Refract pane opened.' : `The Refract pane waits for room: ${String(opened.reason)}` }
  })

  on('ui.close', { id: PANE }, async ($, e, next) => {
    const closed = await next(e)
    stopTranscript()
    if (e.origin.kind === 'person') void quietly(() => change($, b => ({ ...b, closed: true })))
    return closed
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const board = await readBoard($)
    const now = await safeClockNow($)
    if (pollTimer === null && consecutiveFailures < MAX_CONSECUTIVE_FAILURES && (workerRows.length > 0 || hasInProgressCoordinatorStep())) ensurePolling($)
    const chosen = selectedJob(board.selected)
    followTranscript($, chosen)
    const coordinator: Coordinator | null =
      coordinatorState === null
        ? null
        : { ...coordinatorState, elapsedMs: coordinatorStartedAt === null ? null : (coordinatorFinishedAt ?? now) - coordinatorStartedAt }
    return drawPane(
      $,
      e,
      {
        setup,
        braille,
        coordinator,
        plan,
        workers: workerRows,
        daemonDown,
        questions: openQuestions,
        freshness: { updatedAt: lastListAt, updatedWall: lastListWall, polling: pollTimer !== null, pollMs: POLL_INTERVAL_MS },
        selectedId: chosen,
        transcript,
        // Worker created_at is server wall time, so compare it with Date.now().
        wallNow: Date.now(),
        onSelect: id => void quietly(() => change($, b => ({ ...b, selected: id }))),
        expanded: expandedGroups,
        onToggle: key => {
          if (!expandedGroups.delete(key)) expandedGroups.add(key)
          safeInvalidate($)
        },
        issuesOnly,
        onIssuesOnly: () => {
          issuesOnly = !issuesOnly
          safeInvalidate($)
        },
        doneOpen,
        onToggleDone: key => {
          if (!doneOpen.delete(key)) doneOpen.add(key)
          safeInvalidate($)
        },
      },
      board,
      now,
    )
  })
}
