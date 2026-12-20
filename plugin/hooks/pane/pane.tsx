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

/** A worker row's text: mark, agent, board phase, target, then its step count and current step, or its state. */
export function workerText(w: Worker): string {
  const step = w.steps !== null ? `${w.steps.done}/${w.steps.total}${w.steps.current ? ` ${w.steps.current}` : ''}` : w.state
  const phase = w.phase !== null ? `P${w.phase} ` : ''
  return `${w.state === 'running' ? '●' : '○'} ${w.agent.padEnd(7)} ${phase}${w.targetId}  ${step}`.trimEnd()
}

/** A plan phase row's text: mark, number, and title. */
export const phaseText = (p: PlanPhase): string => `  ${PHASE_MARK[p.status] ?? '○'} ${p.number} ${p.title}`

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

  const c = view.coordinator
  if (c !== null) {
    const done = c.steps.filter(s => s.status === 'done').length
    parts.push(
      <Box key="coordinator" flexDirection="row" gap={1} alignItems="flex-start">
        <Box flexGrow={1} flexShrink={1} minWidth={0}>
          <Text color="claude" wrap="truncate-end">{`◆ ${c.title}`}</Text>
        </Box>
        <Box flexShrink={0}>
          <Text mono dimColor>{`${done}/${c.steps.length} ${formatElapsed(c.elapsedMs)}`.trimEnd()}</Text>
        </Box>
      </Box>,
    )
    c.steps.forEach((s, i) => {
      const color = s.status === 'in_progress' ? 'ide' : s.status === 'failed' ? 'error' : undefined
      parts.push(
        <Text key={`step-${i}`} color={color} dimColor={s.status === 'done' || s.status === 'skipped'} wrap="truncate-end">
          {`  ${STEP_MARK[s.status]} ${s.title}`}
        </Text>,
      )
    })
  }

  const plan = view.plan
  if (plan !== null) {
    const done = plan.phases.filter(p => p.status === 'done').length
    parts.push(
      <Box key="plan" flexDirection="row" gap={1} alignItems="flex-start">
        <Box flexGrow={1} flexShrink={1} minWidth={0}>
          <Text color={plan.status === 'BLOCKED' ? 'error' : 'claude'} wrap="truncate-end">{`▤ ${plan.slug}${plan.status === 'ACTIVE' ? '' : ` ${plan.status}`}`}</Text>
        </Box>
        <Box flexShrink={0}>
          <Text mono dimColor>{`${done}/${plan.phases.length} r${plan.revision}`}</Text>
        </Box>
      </Box>,
    )
    if (plan.mentions > 0) {
      parts.push(<Text key="mentions" color="warning">{`  ! ${plan.mentions} ${plan.mentions === 1 ? 'mention' : 'mentions'} for the Coordinator`}</Text>)
    }
    for (const p of plan.phases) {
      parts.push(
        <Text key={`phase-${p.number}`} color={PHASE_COLOR[p.status]} dimColor={p.status === 'done'} wrap="truncate-end">
          {phaseText(p)}
        </Text>,
      )
    }
  }

  if (view.daemonDown) parts.push(<Text key="down" color="error">Refract daemon not reachable</Text>)
  for (const w of view.workers) {
    const isSelected = w.id === view.selectedId
    parts.push(
      <Box key={`job-${w.id}`} flexDirection="row" gap={1} alignItems="flex-start">
        <Box flexGrow={1} flexShrink={1} minWidth={0}>
          <Text mono color={w.state === 'running' ? 'ide' : undefined} wrap="truncate-end">{workerText(w)}</Text>
        </Box>
        <Box flexShrink={0}>
          <Text mono dimColor>{formatElapsed(w.createdAtMs === null ? null : view.wallNow - w.createdAtMs)}</Text>
        </Box>
        <Button key={`select-${w.id}`} plain dimColor={!isSelected} label={isSelected ? '▾' : '▸'} onPress={() => view.onSelect(w.id)} />
      </Box>,
    )
  }

  let tail: RenderElement | undefined
  const t = view.transcript
  if (view.setup.base === undefined) {
    parts.push(<Text key="no-local" dimColor>Transcript needs a local daemon</Text>)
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
