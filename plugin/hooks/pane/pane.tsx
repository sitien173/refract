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
/** The plan board the Coordinator works on. mentions counts posts for the Coordinator since its last board_read. */
export type Plan = { slug: string; status: string; revision: number; phases: PlanPhase[]; mentions: number }

export type View = {
  setup: Setup
  braille: Braille | undefined
  coordinator: Coordinator | null
  plan: Plan | null
  workers: Worker[]
  daemonDown: boolean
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
}

type PaneInput = { [P in RenderSurface]: RenderInputOf<'Pane', P> }[RenderSurface]

/** Why no transcript shows: the pane reads it only from a daemon on this machine. */
const NO_TRANSCRIPT = 'Transcript off: no local daemon address in refract_url or ~/.refract/daemon.json'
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

/** A job's step count and current step, such as "step 2/5 Write tests", or its state when it has no steps. */
const stepText = (w: Worker): string =>
  w.steps !== null ? `step ${w.steps.done}/${w.steps.total}${w.steps.current ? ` ${w.steps.current}` : ''}` : w.state

/** A worker row's text: mark, agent, board phase, target, then its step count and current step, or its state. */
export function workerText(w: Worker): string {
  const phase = w.phase !== null ? `P${w.phase} ` : ''
  return `${w.state === 'running' ? '●' : '○'} ${w.agent.padEnd(7)} ${phase}${w.targetId}  ${stepText(w)}`.trimEnd()
}

/** A plan phase row's text: mark, number, and title. */
export const phaseText = (p: PlanPhase): string => `  ${PHASE_MARK[p.status] ?? '○'} ${p.number} ${p.title}`

/** A job row's text under its phase row: agent, target, and its step count and current step, or its state. */
export const nestedJobText = (w: Worker): string => `    └ ${w.agent} · ${w.targetId} · ${stepText(w)}`

/** A checklist row: a Coordinator step, a plan phase, or one row for both when the step names the phase. */
export type Item = { key: string; text: string; status: 'done' | 'active' | 'failed' | 'warning' | 'idle'; phase: number | null }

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
  const header = (key: string, title: string, color: 'claude' | 'error', right: string): RenderElement => (
    <Box key={key} flexDirection="row" gap={1} alignItems="flex-start">
      <Box flexGrow={1} flexShrink={1} minWidth={0}>
        <Text color={color} wrap="truncate-end">{title}</Text>
      </Box>
      <Box flexShrink={0}>
        <Text mono dimColor>{right.trimEnd()}</Text>
      </Box>
    </Box>
  )
  /** The phases whose rows are drawn: their jobs sit under them, not in the flat job list. */
  const shownPhases = new Set<number>()
  const drawItems = (items: readonly Item[]): void => {
    for (const item of items) {
      parts.push(
        <Text key={item.key} color={ITEM_COLOR[item.status]} dimColor={item.status === 'done'} wrap="truncate-end">
          {item.text}
        </Text>,
      )
      if (item.phase === null) continue
      shownPhases.add(item.phase)
      for (const w of view.workers) if (w.phase === item.phase) parts.push(jobRow(w, true))
    }
  }

  const c = view.coordinator
  const plan = view.plan
  const mentions = (): void => {
    if (plan !== null && plan.mentions > 0) {
      parts.push(<Text key="mentions" color="warning">{`  ! ${plan.mentions} ${plan.mentions === 1 ? 'mention' : 'mentions'} for the Coordinator`}</Text>)
    }
  }
  const merged = c !== null && plan !== null ? mergeChecklist(c, plan) : null
  if (c !== null && plan !== null && merged !== null) {
    const done = merged.filter(i => i.status === 'done').length
    const status = plan.status === 'ACTIVE' ? '' : ` ${plan.status}`
    parts.push(header('coordinator', `◆ ${c.title}${status}`, plan.status === 'BLOCKED' ? 'error' : 'claude', `${done}/${merged.length} ${formatElapsed(c.elapsedMs)}`))
    mentions()
    drawItems(merged)
  } else {
    if (c !== null) {
      const done = c.steps.filter(s => s.status === 'done').length
      parts.push(header('coordinator', `◆ ${c.title}`, 'claude', `${done}/${c.steps.length} ${formatElapsed(c.elapsedMs)}`))
      drawItems(c.steps.map(stepItem))
    }
    if (plan !== null) {
      const done = plan.phases.filter(p => p.status === 'done').length
      const status = plan.status === 'ACTIVE' ? '' : ` ${plan.status}`
      parts.push(header('plan', `▤ ${plan.slug}${status}`, plan.status === 'BLOCKED' ? 'error' : 'claude', `${done}/${plan.phases.length} rev ${plan.revision}`))
      mentions()
      drawItems(plan.phases.map(phaseItem))
    }
  }

  if (view.daemonDown) parts.push(<Text key="down" color="error">Refract daemon not reachable</Text>)
  for (const w of view.workers) if (w.phase === null || !shownPhases.has(w.phase)) parts.push(jobRow(w, false))

  let tail: RenderElement | undefined
  const t = view.transcript
  if (view.setup.base === undefined) {
    if (view.selectedId !== undefined) parts.push(<Text key="no-local" dimColor>{NO_TRANSCRIPT}</Text>)
  } else if (t !== undefined) {
    const worker = view.workers.find(w => w.id === t.job)
    const agent = worker?.agent
    parts.push(
      <Box key="transcript" flexDirection="row" gap={1} alignItems="flex-start">
        <Box flexGrow={1} flexShrink={1} minWidth={0}>
          <Text dimColor wrap="truncate-end">{`Transcript · ${agent !== undefined ? `${agent} ` : ''}${t.job.slice(0, 8)}${toolSummary(t.toolCounts)}`}</Text>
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
