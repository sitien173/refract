// The pane: the map, the Coordinator checklist, the plan board, the job rows, and the transcript of the selected job.
// Adapted from lot-map hooks/pane.tsx (MIT).
import type { EngineInterface, RenderElement, RenderInputOf, RenderSurface } from 'claude-code'

import type { Board } from '../../types'
import { quietly } from './board'
import { drawMap } from './draw'
import type { Setup } from './setup'
import { drawBraille } from './terminal'
import type { Braille } from './terminal'
import type { Line, Transcript } from './transcript'

export type StepStatus = 'pending' | 'in_progress' | 'done' | 'skipped' | 'failed'
export type Coordinator = { title: string; steps: { title: string; status: StepStatus }[]; elapsedMs: number | null }
export type Worker = {
  id: string
  agent: string
  targetId: string
  state: string
  steps: { done: number; total: number; current: string | null } | null
  createdAtMs: number | null
  /** The board phase of the job, or null for a job without a phase. */
  phase: number | null
}

export type PlanPhase = { number: number; title: string; status: string }
/**
 * The plan board the Coordinator works on. mentions counts posts for the Coordinator since its last board_read.
 * nextAction and currentPhase come from the board state, null when the board has none.
 */
export type Plan = { slug: string; status: string; revision: number; phases: PlanPhase[]; mentions: number; nextAction?: string | null; currentPhase?: number | null }

/** A worker question that has no answer yet: the job and its agent, never the question text. */
export type Question = { job: string; agent: string }

/** When the job list last arrived, by the engine clock and by the wall clock, and whether the job poll runs. */
export type Freshness = { updatedAt: number | null; updatedWall: number | null; polling: boolean; pollMs: number }

export type View = {
  setup: Setup
  braille: Braille | undefined
  coordinator: Coordinator | null
  plan: Plan | null
  workers: Worker[]
  daemonDown: boolean
  /** The worker questions that wait for an answer. */
  questions: readonly Question[]
  freshness: Freshness
  selectedId: string | undefined
  transcript: Transcript | undefined
  wallNow: number
  onSelect: (id: string) => void
  /** The keys of the row groups the person opened. */
  expanded: ReadonlySet<string>
  onToggle: (key: string) => void
  /** The transcript shows only failed tools, notices, and changed files. */
  issuesOnly: boolean
  onIssuesOnly: () => void
  /** The keys of the folded runs of finished checklist rows the person opened. */
  doneOpen: ReadonlySet<string>
  onToggleDone: (key: string) => void
}

type PaneInput = { [P in RenderSurface]: RenderInputOf<'Pane', P> }[RenderSurface]

/** Why no transcript shows, and what brings it: the pane reads it only from a daemon on this machine. */
export const NO_TRANSCRIPT = 'Transcripts do not show: neither refract_url nor ~/.refract/daemon.json gives a daemon address on this machine.'
export const NO_TRANSCRIPT_FIX = 'To see them, run `refract serve` on this machine or set refract_url to a loopback address such as http://127.0.0.1:8765/mcp, then restart Claude Code.'
/** What a lost daemon stops, and how the person brings it back. Polling restarts at the next Refract tool call. */
export const DAEMON_DOWN = 'Refract daemon not reachable: repeated job polls failed, so job rows and the plan board stopped updating.'
export const DAEMON_DOWN_FIX = 'Check it with `refract status` and start it with `refract serve`. The pane polls again at the next Refract tool call.'
/**
 * The poll intervals with no new job list after which the data counts as stale: two polls in a row brought
 * nothing, and the extra half interval lets one slow reply pass without a warning.
 */
export const STALE_POLLS = 2.5
/** The most transcript rows a drawing holds; the newest stay. */
const SHOWN_LINES = 200
/** The longest a message row gets before it is cut. */
const LONG_TEXT = 400
/** The fewest rows of one fold in a row that fold into a group. */
const MIN_GROUP = 2
/** The most rows the pinned result of a finished job takes. */
const RESULT_LINES = 3

const STEP_MARK: Record<StepStatus, string> = { done: '✓', in_progress: '●', pending: '○', skipped: '-', failed: '✕' }
const OK_STATES = new Set(['completed', 'success', 'succeeded', 'ok'])
const PHASE_MARK: Record<string, string> = { todo: '○', implementing: '●', implemented: '◐', reviewing: '●', done: '✓', blocked: '✕', requeued: '↺' }
const PHASE_COLOR: Record<string, 'ide' | 'error' | 'warning'> = { implementing: 'ide', reviewing: 'ide', blocked: 'error', requeued: 'warning' }

export function formatElapsed(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms) || ms < 0) return ''
  const s = Math.floor(ms / 1000)
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}m${String(s % 60).padStart(2, '0')}s`
  return `${Math.floor(m / 60)}h${String(m % 60).padStart(2, '0')}m`
}

const oneLine = (text: string): string => {
  const flat = text.replace(/\s+/g, ' ').trim()
  return flat.length > LONG_TEXT ? `${flat.slice(0, LONG_TEXT)}…` : flat
}

/** The width of a label in the status block, such as "Blocker". */
const LABEL_WIDTH = 9
/** The most running jobs the status block names; the rest are counted. */
const STATUS_AGENTS = 3
/** Board phase statuses of a phase in work. */
const WORK_PHASES = new Set(['implementing', 'implemented', 'reviewing', 'requeued', 'blocked'])

const pad2 = (n: number): string => String(n).padStart(2, '0')

/** A wall time as local HH:MM:SS, or Unknown. */
export function clockTime(wall: number | null): string {
  if (wall === null || !Number.isFinite(wall)) return 'Unknown'
  const d = new Date(wall)
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`
}

/** How fresh the job list is: its age while the poll runs, stale past STALE_POLLS intervals, its time once the poll stopped. */
export function freshnessText(f: Freshness, now: number): { text: string; tone: 'fresh' | 'stale' | 'paused' } {
  const every = `job list checked every ${Math.round(f.pollMs / 1000)}s`
  if (f.updatedAt === null) return f.polling ? { text: `Waiting for the first update · ${every}`, tone: 'fresh' } : { text: 'Not updated yet', tone: 'paused' }
  if (!f.polling) return { text: `Updated at ${clockTime(f.updatedWall)} · checks paused until the next Refract call`, tone: 'paused' }
  const age = Math.max(0, now - f.updatedAt)
  if (age > f.pollMs * STALE_POLLS) return { text: `Stale: no update for ${formatElapsed(age)} · ${every}`, tone: 'stale' }
  return { text: `Updated ${formatElapsed(age)} ago · ${every}`, tone: 'fresh' }
}

/** "1 of 3 phases done", with the noun in the plural for any count but one. */
export const countText = (done: number, total: number, noun: string): string => `${done} of ${total} ${total === 1 ? noun : `${noun}s`} done`

/** A job's step count and current step, such as "step 2/5 Write tests", or its state when it has no steps. */
const stepText = (w: Worker): string =>
  w.steps !== null ? `step ${w.steps.done}/${w.steps.total}${w.steps.current ? ` ${w.steps.current}` : ''}` : w.state

/** A worker row's text: mark, agent, board phase, target, then its step count and current step, or its state. */
export function workerText(w: Worker): string {
  const phase = w.phase !== null ? `phase ${w.phase} ` : ''
  return `${w.state === 'running' ? '●' : '○'} ${w.agent.padEnd(7)} ${phase}${w.targetId}  ${stepText(w)}`.trimEnd()
}

/** A plan phase row's text: mark, number, and title. */
export const phaseText = (p: PlanPhase): string => `  ${PHASE_MARK[p.status] ?? '○'} ${p.number} ${p.title}`

/** A job row's text under its phase row: agent, target, and its step count and current step, or its state. */
export const nestedJobText = (w: Worker): string => `    └ ${w.agent} · ${w.targetId} · ${stepText(w)}`

/** A checklist row: a Coordinator step, a plan phase, or one row for both when the step names the phase. */
export type Item = { key: string; text: string; status: 'done' | 'active' | 'failed' | 'warning' | 'idle'; phase: number | null; skipped?: true }

const ITEM_COLOR: Record<Item['status'], 'ide' | 'error' | 'warning' | undefined> = { done: undefined, active: 'ide', failed: 'error', warning: 'warning', idle: undefined }
const PHASE_STATE: Record<string, Item['status']> = { done: 'done', implementing: 'active', reviewing: 'active', blocked: 'failed', requeued: 'warning' }
const STEP_STATE: Record<StepStatus, Item['status']> = { done: 'done', skipped: 'done', in_progress: 'active', failed: 'failed', pending: 'idle' }
/** A Coordinator step title that names a plan phase, such as "Phase 2: Tools". */
const PHASE_STEP = /^phase\s+(\d+)\b/i

export const phaseItem = (p: PlanPhase): Item => ({ key: `phase-${p.number}`, text: phaseText(p), status: PHASE_STATE[p.status] ?? 'idle', phase: p.number })
export const stepItem = (s: Coordinator['steps'][number], i: number): Item => ({
  key: `step-${i}`,
  text: `  ${STEP_MARK[s.status]} ${s.title}`,
  status: STEP_STATE[s.status],
  phase: null,
  ...(s.status === 'skipped' ? { skipped: true as const } : {}),
})

/**
 * One checklist from the Coordinator steps and the plan phases, or null when no step names a phase of the plan.
 * A step that names a phase becomes that phase's row, with the board status. The other steps stay as they are,
 * and the phases no step names follow the last phase row.
 */
export function mergeChecklist(c: Coordinator, plan: Plan): Item[] | null {
  const phases = new Map(plan.phases.map(p => [p.number, p]))
  const used = new Set<number>()
  const items = c.steps.map((s, i) => {
    const named = PHASE_STEP.exec(s.title)
    const p = named === null ? undefined : phases.get(Number(named[1]))
    if (p === undefined || used.has(p.number)) return stepItem(s, i)
    used.add(p.number)
    return phaseItem(p)
  })
  if (used.size === 0) return null
  const rest = plan.phases.filter(p => !used.has(p.number)).map(phaseItem)
  const last = items.reduce((at, item, i) => (item.phase !== null ? i : at), -1)
  items.splice(last + 1, 0, ...rest)
  return items
}

/** A checklist row as the pane draws it: one item, or a folded run of finished items. */
export type ChecklistRow = { item: Item } | { key: string; items: Item[] }

/**
 * The items with each run of MIN_GROUP or more finished items folded into one row. A finished phase with a job
 * under it stays out of a run, so its job row still shows. The key follows the run's first item, so the run
 * stays open as more items finish after it.
 */
export function foldDone(items: readonly Item[], hasJobs: (phase: number) => boolean = () => false): ChecklistRow[] {
  const rows: ChecklistRow[] = []
  let run: Item[] = []
  const flush = (): void => {
    const first = run[0]
    if (first !== undefined && run.length >= MIN_GROUP) rows.push({ key: `done-${first.key}`, items: run })
    else for (const item of run) rows.push({ item })
    run = []
  }
  for (const item of items) {
    if (item.status === 'done' && (item.phase === null || !hasJobs(item.phase))) {
      run.push(item)
      continue
    }
    flush()
    rows.push({ item })
  }
  flush()
  return rows
}

/** A folded run's text, such as "✓ Phases 1 to 5 done" or "✓ Phase 3 and 2 steps done or skipped". */
export function doneText(items: readonly Item[]): string {
  const phases = items.flatMap(i => (i.phase === null ? [] : [i.phase]))
  const steps = items.length - phases.length
  const parts: string[] = []
  const last = phases[phases.length - 1]
  if (phases.length === 1) parts.push(`Phase ${phases[0]}`)
  else if (phases.length > 1) {
    const isRange = phases.every((n, i) => i === 0 || n === (phases[i - 1] as number) + 1)
    parts.push(isRange ? `Phases ${phases[0]} to ${last}` : `Phases ${phases.join(', ')}`)
  }
  if (steps > 0) parts.push(`${steps} ${steps === 1 ? 'step' : 'steps'}`)
  return `✓ ${parts.join(' and ')} ${items.some(i => i.skipped) ? 'done or skipped' : 'done'}`
}

/**
 * The phase the plan is on, as "2 Tools · implementing": the board's current_phase, else the first phase in work;
 * null when the board names none.
 */
export function currentPhaseText(plan: Plan): string | null {
  const named = plan.currentPhase != null ? plan.phases.find(p => p.number === plan.currentPhase) : undefined
  if (named === undefined && plan.currentPhase != null) return `${plan.currentPhase} · not on the board`
  const p = named ?? plan.phases.find(p => WORK_PHASES.has(p.status))
  return p === undefined ? null : `${p.number} ${p.title} · ${p.status}`.replace(/ {2,}/g, ' ')
}

/** The Coordinator step in progress, or what the steps say when none is. */
export function currentStepText(c: Coordinator): string {
  const active = c.steps.find(s => s.status === 'in_progress')
  if (active !== undefined) return active.title
  if (c.steps.every(s => s.status === 'done' || s.status === 'skipped')) return 'All steps done'
  return 'None in progress'
}

/** A running job as the status block names it: agent, target, phase, and its step count or state. */
export const agentText = (w: Worker): string =>
  `${w.agent || 'Unknown agent'} on ${w.targetId || 'unknown target'}${w.phase !== null ? ` · phase ${w.phase}` : ''} · ${stepText(w)}`

/** What holds the work up: a blocked board with its next action, blocked phases, failed steps, and unanswered questions. */
export function blockerTexts(c: Coordinator | null, plan: Plan | null, questions: readonly Question[], workers: readonly Worker[]): string[] {
  const out: string[] = []
  if (plan !== null && plan.status === 'BLOCKED') out.push(`Plan board ${plan.slug} is BLOCKED · next action: ${plan.nextAction ? oneLine(plan.nextAction) : 'Not set'}`)
  for (const p of plan?.phases ?? []) if (p.status === 'blocked') out.push(`Phase ${p.number} ${p.title} is blocked`.replace(/ {2,}/g, ' '))
  for (const s of c?.steps ?? []) if (s.status === 'failed') out.push(`Coordinator step failed: ${s.title}`)
  for (const q of questions) {
    const agent = q.agent || workers.find(w => w.id === q.job)?.agent || 'job'
    out.push(`${agent} ${q.job.slice(0, 8)} asked a question that waits for an answer`)
  }
  return out
}

/** A transcript row's text. */
export function lineText(l: Line): string {
  switch (l.kind) {
    case 'tool':
      return `${l.state === 'running' ? '●' : OK_STATES.has(l.state ?? 'completed') ? '✓' : '✕'} ${l.text}${l.detail ? ` ${l.detail}` : ''}`
    case 'assistant':
      return oneLine(l.text)
    case 'thinking':
      return `… ${oneLine(l.text)}`
    case 'file':
      return `✎ ${l.text}`
    case 'notice':
      return `! ${oneLine(l.text)}`
    default:
      return l.text
  }
}

/** A tool row that ended in a state other than success. */
const isFailed = (l: Line): boolean => l.kind === 'tool' && l.state !== undefined && l.state !== 'running' && !OK_STATES.has(l.state)

/** A row the issues filter keeps: a failed tool, a notice, or a changed file. */
export const isIssue = (l: Line): boolean => isFailed(l) || l.kind === 'notice' || l.kind === 'file'

/** The fold a row joins: thinking, or a finished tool by name; none for any other row. */
const foldOf = (l: Line): string | undefined =>
  l.kind === 'thinking' ? 'thinking' : l.kind === 'tool' && OK_STATES.has(l.state ?? 'completed') ? `tool:${l.text}` : undefined

/** A transcript row as the pane draws it: one line, or a run of rows of one fold. */
export type Row = { line: Line } | { key: string; lines: Line[] }

/** The lines with each run of MIN_GROUP or more thinking rows, or finished rows of one tool, folded into a group. */
export function foldRows(lines: readonly Line[]): Row[] {
  const rows: Row[] = []
  let run: Line[] = []
  let runAt = 0
  const flush = (): void => {
    const first = run[0]
    if (first !== undefined && run.length >= MIN_GROUP) rows.push({ key: `${first.attempt}:${first.entity ?? `${foldOf(first)}@${runAt}`}`, lines: run })
    else for (const line of run) rows.push({ line })
    run = []
  }
  lines.forEach((l, i) => {
    const fold = foldOf(l)
    const first = run[0]
    if (first !== undefined && (fold === undefined || fold !== foldOf(first) || first.attempt !== l.attempt)) flush()
    if (fold === undefined) {
      rows.push({ line: l })
      return
    }
    if (run.length === 0) runAt = i
    run.push(l)
  })
  flush()
  return rows
}

/** A group row's text: mark, tool or thinking, count, and the detail or text of its newest row. */
export function groupText(lines: readonly Line[]): string {
  const first = lines[0]
  const last = lines[lines.length - 1]
  if (first?.kind === 'thinking') return `… thinking ×${lines.length} · ${oneLine(last?.text ?? '')}`
  return `✓ ${first?.text ?? ''} ×${lines.length}${last?.detail ? ` · ${last.detail}` : ''}`
}

/** The transcript heading's tool count, most used tool first, or nothing before the first tool. */
export function toolSummary(counts: Record<string, number>): string {
  const sorted = Object.entries(counts).sort((a, b) => b[1] - a[1])
  const total = sorted.reduce((sum, [, n]) => sum + n, 0)
  if (total === 0) return ''
  return ` · ${total} ${total === 1 ? 'tool' : 'tools'}: ${sorted.map(([name, n]) => `${n} ${name}`).join(', ')}`
}

export async function drawPane($: EngineInterface, e: PaneInput, view: View, board: Board, now: number): Promise<RenderElement> {
  const { Box, Text, Button, Progress } = $.ui.resolve(e)
  const parts: RenderElement[] = []

  if (e.surface === 'terminal') {
    const map = view.braille === undefined ? undefined : await quietly(() => drawBraille($, e, board, now, view.braille as Braille))
    if (map !== undefined) parts.push(map)
  } else {
    const { Svg } = $.ui.resolve(e)
    parts.push(<Svg key="map" source={drawMap(board, now, view.setup)} alt="Refract map" />)
  }

  /** A job row: flat with its phase tag, or nested under its phase row. */
  const jobRow = (w: Worker, isNested: boolean): RenderElement => {
    const isSelected = w.id === view.selectedId
    return (
      <Box key={`job-${w.id}`} flexDirection="row" gap={1} alignItems="flex-start">
        <Box flexGrow={1} flexShrink={1} minWidth={0}>
          <Text mono color={!isNested && w.state === 'running' ? 'ide' : undefined} wrap="truncate-end">
            {isNested ? nestedJobText(w) : workerText(w)}
          </Text>
        </Box>
        <Box flexShrink={0}>
          <Text mono dimColor>{formatElapsed(w.createdAtMs === null ? null : view.wallNow - w.createdAtMs)}</Text>
        </Box>
        <Button key={`select-${w.id}`} plain dimColor={!isSelected} label={isSelected ? '▾' : '▸'} onPress={() => view.onSelect(w.id)} />
      </Box>
    )
  }
  /** A section heading: a bold title, and its counts at the right; a blank line above it sets it apart. */
  const header = (key: string, title: string, color: 'claude' | 'error', right: string): RenderElement => (
    <Box key={key} flexDirection="row" gap={1} alignItems="flex-start" marginTop={1}>
      <Box flexGrow={1} flexShrink={1} minWidth={0}>
        <Text color={color} weight="bold" wrap="truncate-end">
          {title}
        </Text>
      </Box>
      <Box flexShrink={0}>
        <Text mono>{right.trimEnd()}</Text>
      </Box>
    </Box>
  )
  /** The phases whose rows are drawn: their jobs sit under them, not in the flat job list. */
  const shownPhases = new Set<number>()
  const drawItem = (item: Item): void => {
    parts.push(
      <Text key={item.key} color={ITEM_COLOR[item.status]} dimColor={item.status === 'done'} wrap="truncate-end">
        {item.text}
      </Text>,
    )
    if (item.phase === null) return
    shownPhases.add(item.phase)
    for (const w of view.workers) if (w.phase === item.phase) parts.push(jobRow(w, true))
  }
  /** The items, with each run of finished items folded into one row that its toggle opens. */
  const drawItems = (items: readonly Item[]): void => {
    for (const row of foldDone(items, phase => view.workers.some(w => w.phase === phase))) {
      if ('item' in row) {
        drawItem(row.item)
        continue
      }
      const isOpen = view.doneOpen.has(row.key)
      parts.push(
        <Box key={`row-${row.key}`} flexDirection="row" gap={1} alignItems="flex-start">
          <Button key={row.key} plain dimColor={!isOpen} label={isOpen ? '▾' : '▸'} onPress={() => view.onToggleDone(row.key)} />
          <Box flexGrow={1} flexShrink={1} minWidth={0}>
            <Text wrap="truncate-end">{doneText(row.items)}</Text>
          </Box>
        </Box>,
      )
      // A folded phase row still counts as shown, so its jobs do not move to the flat list.
      for (const item of row.items) if (item.phase !== null) shownPhases.add(item.phase)
      if (isOpen) for (const item of row.items) drawItem(item)
    }
  }

  const c = view.coordinator
  const plan = view.plan

  if (view.daemonDown) {
    parts.push(
      <Box key="down" flexDirection="column">
        <Text color="error" weight="bold" wrap="wrap">
          {DAEMON_DOWN}
        </Text>
        <Text wrap="wrap">{DAEMON_DOWN_FIX}</Text>
      </Box>,
    )
  }

  if (c !== null || plan !== null || view.workers.length > 0) {
    const statusRow = (key: string, label: string, value: string, color?: 'ide' | 'error' | 'warning', wrap: 'wrap' | 'truncate-end' = 'truncate-end'): RenderElement => (
      <Text key={key} wrap={wrap}>
        <Text dimColor>{label.padEnd(LABEL_WIDTH)}</Text>
        <Text color={color}>{value}</Text>
      </Text>
    )
    const rows: RenderElement[] = [
      <Text key="status-title" weight="bold">
        Now
      </Text>,
    ]
    if (plan !== null) {
      const phase = currentPhaseText(plan)
      rows.push(statusRow('status-phase', 'Phase', phase ?? 'Not set', phase !== null ? 'ide' : undefined))
    }
    if (c !== null) rows.push(statusRow('status-step', 'Step', currentStepText(c), c.steps.some(s => s.status === 'in_progress') ? 'ide' : undefined))
    const runningJobs = view.workers.filter(w => w.state === 'running')
    const queued = view.workers.length - runningJobs.length
    const waiting = queued > 0 ? ` · ${queued} more not running` : ''
    if (runningJobs.length === 0) rows.push(statusRow('status-agent', 'Agent', `None running${waiting}`))
    runningJobs.slice(0, STATUS_AGENTS).forEach((w, i) => rows.push(statusRow(`status-agent-${i}`, i === 0 ? 'Agent' : '', agentText(w), 'ide')))
    if (runningJobs.length > STATUS_AGENTS) rows.push(statusRow('status-agent-more', '', `and ${runningJobs.length - STATUS_AGENTS} more running${waiting}`))
    else if (runningJobs.length > 0 && queued > 0) rows.push(statusRow('status-agent-more', '', `${queued} more not running`))
    const blockers = blockerTexts(c, plan, view.questions, view.workers)
    if (blockers.length === 0) rows.push(statusRow('status-blockers', 'Blockers', 'None reported'))
    // A blocker wraps instead of losing its end: the next action is what the person acts on.
    blockers.forEach((b, i) => rows.push(statusRow(`status-blocker-${i}`, i === 0 ? 'Blocker' : '', b, 'error', 'wrap')))
    const fresh = freshnessText(view.freshness, now)
    rows.push(
      <Text key="status-fresh" color={fresh.tone === 'stale' ? 'warning' : undefined} dimColor={fresh.tone !== 'stale'} wrap="truncate-end">
        {fresh.text}
      </Text>,
    )
    parts.push(
      <Box key="status" flexDirection="column">
        {rows}
      </Box>,
    )
  }

  const mentions = (): void => {
    if (plan !== null && plan.mentions > 0) {
      parts.push(<Text key="mentions" color="warning">{`  ! ${plan.mentions} ${plan.mentions === 1 ? 'mention' : 'mentions'} for the Coordinator`}</Text>)
    }
  }
  const elapsed = (ms: number | null): string => {
    const text = formatElapsed(ms)
    return text === '' ? '' : ` · ${text} elapsed`
  }
  const statusTag = (p: Plan): string => (p.status === 'ACTIVE' || p.status === '' ? '' : ` · ${p.status}`)
  const merged = c !== null && plan !== null ? mergeChecklist(c, plan) : null
  if (c !== null && plan !== null && merged !== null) {
    const done = merged.filter(i => i.status === 'done').length
    parts.push(header('coordinator', `◆ ${c.title}${statusTag(plan)}`, plan.status === 'BLOCKED' ? 'error' : 'claude', `${done} of ${merged.length} done${elapsed(c.elapsedMs)}`))
    parts.push(
      <Text key="merged-note" dimColor wrap="truncate-end">
        {`Coordinator steps merged with plan board ${plan.slug}, revision ${plan.revision}`}
      </Text>,
    )
    mentions()
    drawItems(merged)
  } else {
    if (c !== null) {
      const done = c.steps.filter(s => s.status === 'done').length
      parts.push(header('coordinator', `◆ Coordinator steps · ${c.title}`, 'claude', `${countText(done, c.steps.length, 'step')}${elapsed(c.elapsedMs)}`))
      drawItems(c.steps.map(stepItem))
    }
    if (plan !== null) {
      const done = plan.phases.filter(p => p.status === 'done').length
      parts.push(header('plan', `▤ Plan board ${plan.slug}${statusTag(plan)}`, plan.status === 'BLOCKED' ? 'error' : 'claude', `${countText(done, plan.phases.length, 'phase')} · revision ${plan.revision}`))
      mentions()
      drawItems(plan.phases.map(phaseItem))
    }
  }

  const flatJobs = view.workers.filter(w => w.phase === null || !shownPhases.has(w.phase))
  if (flatJobs.length > 0) {
    parts.push(
      <Box key="jobs-title" flexDirection="column" marginTop={1}>
        <Text weight="bold">{shownPhases.size > 0 ? 'Other active jobs' : 'Active jobs'}</Text>
      </Box>,
    )
  }
  for (const w of flatJobs) parts.push(jobRow(w, false))

  let tail: RenderElement | undefined
  const t = view.transcript
  if (view.setup.base === undefined) {
    if (view.selectedId !== undefined) {
      parts.push(
        <Box key="no-local" flexDirection="column" marginTop={1}>
          <Text color="warning" wrap="wrap">
            {NO_TRANSCRIPT}
          </Text>
          <Text wrap="wrap">{NO_TRANSCRIPT_FIX}</Text>
        </Box>,
      )
    }
  } else if (t !== undefined) {
    const worker = view.workers.find(w => w.id === t.job)
    const agent = worker?.agent
    parts.push(
      <Box key="transcript" flexDirection="row" gap={1} alignItems="flex-start" marginTop={1}>
        <Box flexGrow={1} flexShrink={1} minWidth={0}>
          <Text weight="bold" wrap="truncate-end">{`Transcript · ${agent !== undefined ? `${agent} ` : ''}${t.job.slice(0, 8)}${toolSummary(t.toolCounts)}`}</Text>
        </Box>
        <Button key="transcript-filter" plain dimColor={!view.issuesOnly} label={`${view.issuesOnly ? '■' : '□'} issues`} onPress={view.onIssuesOnly} />
        <Button key="transcript-end" plain dimColor label="↓ end" onPress={() => quietly(() => $.ui.scroll({ in: e.requestId, to: 'end' }))} />
      </Box>,
    )
    const steps = worker?.steps
    if (steps != null && steps.total > 0) {
      parts.push(<Progress key="steps" label={steps.current || 'Steps'} value={steps.done} max={steps.total} valueText={`${steps.done}/${steps.total}`} />)
    }
    const result = t.done ? t.lines.findLast(l => l.kind === 'assistant' && l.text.trim() !== '') : undefined
    if (result !== undefined) {
      parts.push(
        <Text key="result" wrap="wrap" maxLines={RESULT_LINES}>
          {`Result: ${oneLine(result.text)}`}
        </Text>,
      )
    }
    let n = 0
    const drawLine = (l: Line, indent = ''): RenderElement => {
      const isLong = l.kind === 'assistant' || l.kind === 'notice'
      const color = l.kind === 'tool' && l.state === 'running' ? 'ide' : l.kind === 'notice' || isFailed(l) ? 'error' : undefined
      n += 1
      return (
        <Text key={`line-${n}`} color={color} dimColor={l.kind === 'thinking' || l.kind === 'event'} wrap={isLong ? 'wrap' : 'truncate-end'}>
          {indent + lineText(l)}
        </Text>
      )
    }
    const rows: RenderElement[] = []
    for (const row of foldRows(view.issuesOnly ? t.lines.filter(isIssue) : t.lines)) {
      if ('line' in row) {
        rows.push(drawLine(row.line))
        continue
      }
      const isOpen = view.expanded.has(row.key)
      rows.push(
        <Box key={`group-${row.key}`} flexDirection="row" gap={1} alignItems="flex-start">
          <Button key={`toggle-${row.key}`} plain dimColor={!isOpen} label={isOpen ? '▾' : '▸'} onPress={() => view.onToggle(row.key)} />
          <Box flexGrow={1} flexShrink={1} minWidth={0}>
            <Text dimColor={row.lines[0]?.kind === 'thinking'} wrap="truncate-end">{groupText(row.lines)}</Text>
          </Box>
        </Box>,
      )
      if (isOpen) for (const l of row.lines) rows.push(drawLine(l, '  '))
    }
    rows.splice(0, Math.max(0, rows.length - SHOWN_LINES))
    if (t.note !== undefined) rows.push(<Text key="note" color="error">{t.note}</Text>)
    else if (rows.length === 0) rows.push(<Text key="waiting" dimColor>{view.issuesOnly ? 'No failed tools, notices, or changed files' : 'Waiting for transcript'}</Text>)
    tail = <Box key="lines" flexDirection="column" overflowY="scroll">{rows}</Box>
  }

  if (parts.length === 0 && tail === undefined) parts.push(<Text key="empty" dimColor>No Refract work yet</Text>)
  return (
    <Box flexDirection="column">
      {parts}
      {tail !== undefined ? [tail] : []}
    </Box>
  )
}
