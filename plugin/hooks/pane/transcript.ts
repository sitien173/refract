// The live transcript of one job: pages from the daemon's loopback output route, folded into rows the pane shows.
// The folding follows server/web/src/transcript/reduce.ts, cut down to what a pane row needs.

export type LineKind = 'assistant' | 'thinking' | 'tool' | 'file' | 'notice' | 'event'

/** detail is a tool row's short input, such as its path or command. */
export type Line = { kind: LineKind; text: string; attempt: number; entity?: string; state?: string; detail?: string }

export type Transcript = {
  job: string
  lines: Line[]
  /** The cursor for the next page. */
  next: number
  /** No more pages will come: the job is terminal and the last page is read, or the transcript is gone. */
  done: boolean
  /** A line the pane shows in place of rows, such as "Transcript no longer available". */
  note?: string
  /** The row of each tool by attempt and entity. */
  tools: Record<string, number>
  /** The row that the next text delta of the same message extends. */
  active: number | null
  failures: number
  /** The tool rows the job made, by tool name; rows dropped past MAX_LINES still count. */
  toolCounts: Record<string, number>
}

/** The most rows a transcript keeps; older rows go first. */
export const MAX_LINES = 400

export function emptyTranscript(job: string): Transcript {
  return { job, lines: [], next: 0, done: false, tools: {}, active: null, failures: 0, toolCounts: {} }
}

/** The most characters a tool row's detail keeps. */
const DETAIL_LIMIT = 80
const DETAIL_KEYS = ['description', 'command', 'file_path', 'path', 'pattern', 'url', 'query'] as const
const PATH_KEYS = new Set<string>(['file_path', 'path'])
/** The path segments a long path keeps at its end. */
const PATH_TAIL = 3

const clip = (text: string): string => {
  const line = (text.split('\n')[0] ?? '').trim()
  return line.length > DETAIL_LIMIT ? `${line.slice(0, DETAIL_LIMIT)}…` : line
}

const shortPath = (path: string): string => {
  const parts = path.split(/[\\/]+/).filter(Boolean)
  return parts.length > PATH_TAIL ? `…/${parts.slice(-PATH_TAIL).join('/')}` : path
}

/** A tool input's short activity or path, picked as the dashboard's brief picks it; a long path keeps its last segments. */
export function detailOf(input: unknown): string {
  if (typeof input === 'string') return clip(input)
  if (input === null || typeof input !== 'object') return ''
  for (const key of DETAIL_KEYS) {
    const value = (input as Record<string, unknown>)[key]
    if (typeof value === 'string' && value) return clip(PATH_KEYS.has(key) ? shortPath(value) : value)
  }
  return ''
}

export type Page = { events: Record<string, unknown>[]; next: number; hasMore: boolean; available: boolean; terminal: boolean }

/** A page as the output route returns it, or undefined for anything else. */
export function parsePage(text: string): Page | undefined {
  let raw: unknown
  try {
    raw = JSON.parse(text)
  } catch {
    return undefined
  }
  if (raw === null || typeof raw !== 'object') return undefined
  const page = raw as Record<string, unknown>
  if (!Array.isArray(page.events) || typeof page.next !== 'number') return undefined
  return {
    events: page.events.filter((e): e is Record<string, unknown> => e !== null && typeof e === 'object' && !Array.isArray(e)),
    next: page.next,
    hasMore: page.has_more === true,
    available: page.available !== false,
    terminal: page.terminal === true,
  }
}

/** The events folded into the rows: text deltas of one message join one row, a tool's start and end share one. */
export function applyEvents(t: Transcript, events: readonly Record<string, unknown>[]): Transcript {
  if (events.length === 0) return t
  const lines = [...t.lines]
  const tools = { ...t.tools }
  const toolCounts = { ...t.toolCounts }
  let active = t.active
  const edit = (i: number): Line => {
    const copy = { ...(lines[i] as Line) }
    lines[i] = copy
    return copy
  }
  for (const event of events) {
    const kind = String(event.kind ?? event.type ?? 'unknown')
    const data = (event.data !== null && typeof event.data === 'object' ? event.data : event) as Record<string, unknown>
    const attempt = Number(event.attempt ?? data.attempt ?? 1)
    const entity = String(event.entity_id ?? data.entity_id ?? '')
    const own = entity ? { entity } : {}
    if (kind === 'assistant.text.delta' || kind === 'assistant.reasoning.delta') {
      const lineKind: LineKind = kind === 'assistant.text.delta' ? 'assistant' : 'thinking'
      const text = String(data.text ?? data.text_delta ?? '')
      const prev = active !== null ? lines[active] : undefined
      if (active !== null && prev !== undefined && prev.kind === lineKind && prev.attempt === attempt && (prev.entity ?? '') === entity) {
        edit(active).text += text
      } else {
        lines.push({ kind: lineKind, text, attempt, ...own })
        active = lines.length - 1
      }
      continue
    }
    active = null
    if (kind === 'assistant.message.started' || kind === 'assistant.message.completed' || kind === 'telemetry.updated') continue
    if (kind.startsWith('tool.')) {
      const completing = kind === 'tool.completed'
      const key = `${attempt}:${entity}`
      let at: number | undefined = entity ? tools[key] : undefined
      if (at === undefined && completing && !entity) {
        const found = lines.findIndex(l => l.kind === 'tool' && l.state === 'running' && l.attempt === attempt)
        at = found >= 0 ? found : undefined
      }
      const name = data.tool ?? data.name
      const detail = detailOf(data.input)
      if (at === undefined) {
        const text = String(name ?? 'Tool activity')
        lines.push({ kind: 'tool', text, attempt, ...own, ...(completing ? {} : { state: 'running' }) })
        toolCounts[text] = (toolCounts[text] ?? 0) + 1
        at = lines.length - 1
        if (entity) tools[key] = at
      } else if (!completing && name !== undefined) {
        edit(at).text = String(name)
      }
      if (!completing && detail && at !== undefined) edit(at).detail = detail
      if (completing) edit(at).state = String(data.status ?? 'completed')
      continue
    }
    if (kind === 'attempt.finished') {
      lines.forEach((l, i) => {
        if (l.kind === 'tool' && l.state === 'running' && l.attempt === attempt) edit(i).state = 'interrupted'
      })
      continue
    }
    if (kind === 'file.changed') {
      lines.push({ kind: 'file', text: String(data.path ?? ''), attempt, ...own })
      continue
    }
    if (kind === 'notice') {
      lines.push({ kind: 'notice', text: typeof data.message === 'string' ? data.message : kind, attempt, ...own })
      continue
    }
    lines.push({ kind: 'event', text: kind, attempt, ...own })
  }
  const drop = Math.max(0, lines.length - MAX_LINES)
  if (drop === 0) return { ...t, lines, tools, active, toolCounts }
  const shifted: Record<string, number> = {}
  for (const [k, v] of Object.entries(tools)) if (v >= drop) shifted[k] = v - drop
  return { ...t, lines: lines.slice(drop), tools: shifted, active: active === null || active < drop ? null : active - drop, toolCounts }
}

/** The transcript after one page; done once the job is terminal and nothing more waits. */
export function applyPage(t: Transcript, page: Page): Transcript {
  const next = applyEvents(t, page.events)
  if (!page.available && page.terminal) return { ...next, next: page.next, failures: 0, done: true, note: 'No transcript for this job' }
  return { ...next, next: page.next, failures: 0, done: page.terminal && !page.hasMore }
}

/** The transcript after a request that failed. A 404 means the job is gone; three other failures in a row stop the reads. */
export function applyFailure(t: Transcript, status: number | undefined): Transcript {
  if (status === 404) return { ...t, done: true, note: 'Transcript no longer available' }
  const failures = t.failures + 1
  return failures >= 3 ? { ...t, failures, done: true, note: 'Refract daemon not reachable' } : { ...t, failures }
}

export const outputUrl = (base: string, job: string, after: number): string => `${base}/dashboard/api/jobs/${encodeURIComponent(job)}/output?after=${after}`
