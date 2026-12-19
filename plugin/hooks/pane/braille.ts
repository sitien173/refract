// The braille map (terminalView: braille): the board drawn as cells for a terminal that shows no pictures.
// Adapted from lot-map hooks/braille.ts (MIT). Nothing here touches the engine.
import type { Board, Entry, StationId } from '../../types'
import { ALARM_MS, GLOW_MS, PULSE_MS, shownOf } from './draw'
import { DARK, LIGHT } from './palette'
import type { Palette } from './palette'
import type { Setup } from './setup'
import { STATIONS } from './stations'

const MIN_COLUMNS = 50
const MAX_COLUMNS = 76
const MIN_ROWS = 17
const MAX_ROWS = 21
/** Rows left under the map for the job rows and the first rows of the transcript. */
const FEED_ROWS = 8

/** The cells the map takes in a pane's body, or nothing where the body is too small to read it in. */
export function brailleSize(bodyColumns: number, bodyRows: number): { columns: number; rows: number } | undefined {
  const columns = Math.min(MAX_COLUMNS, Math.floor(bodyColumns))
  const rows = Math.min(MAX_ROWS, Math.floor(bodyRows) - FEED_ROWS)
  return columns >= MIN_COLUMNS && rows >= MIN_ROWS ? { columns, rows } : undefined
}

const DEFAULT = 0x01000000
const SPACE = 0x20
const BRAILLE = 0x2800
const DOTS = [0x01, 0x08, 0x02, 0x10, 0x04, 0x20, 0x40, 0x80]

export type Cells = { columns: number; rows: number; glyph: Uint32Array; ink: Uint32Array; dots: Uint8Array; ground: number }

function blank(columns: number, rows: number, ground: number): Cells {
  const n = columns * rows
  return { columns, rows, glyph: new Uint32Array(n).fill(SPACE), ink: new Uint32Array(n).fill(DEFAULT), dots: new Uint8Array(n), ground }
}

function dot(c: Cells, x: number, y: number, color: number): void {
  const px = Math.round(x)
  const py = Math.round(y)
  if (px < 0 || py < 0 || px >= c.columns * 2 || py >= c.rows * 4) return
  const i = (py >> 2) * c.columns + (px >> 1)
  c.dots[i] = (c.dots[i] ?? 0) | (DOTS[(py & 3) * 2 + (px & 1)] ?? 0)
  c.ink[i] = color
}

function line(c: Cells, x0: number, y0: number, x1: number, y1: number, color: number): void {
  const steps = Math.max(1, Math.ceil(Math.max(Math.abs(x1 - x0), Math.abs(y1 - y0))))
  for (let k = 0; k <= steps; k++) dot(c, x0 + ((x1 - x0) * k) / steps, y0 + ((y1 - y0) * k) / steps, color)
}

function oval(c: Cells, cx: number, cy: number, rx: number, ry: number, color: (round: number) => number, every = 1): void {
  const steps = Math.ceil(2 * Math.PI * Math.max(rx, ry) * 1.5)
  for (let k = 0; k < steps; k += every) {
    const a = (k / steps) * 2 * Math.PI
    dot(c, cx + rx * Math.sin(a), cy - ry * Math.cos(a), color(k / steps))
  }
}

/** Printable ASCII only: a Raster takes one character a column wide and refuses the whole drawing for any other. */
const fits = (code: number): boolean => code >= 0x20 && code < 0x7f

function write(c: Cells, column: number, row: number, text: string, color: number): void {
  if (row < 0 || row >= c.rows) return
  let at = column
  for (const letter of text) {
    if (at >= 0 && at < c.columns) {
      const code = letter.codePointAt(0) ?? SPACE
      const i = row * c.columns + at
      c.glyph[i] = fits(code) ? code : 0x3f
      c.dots[i] = 0
      c.ink[i] = color
    }
    at++
  }
}

const codeAt = (c: Cells, i: number): number => ((c.dots[i] ?? 0) !== 0 ? BRAILLE + (c.dots[i] ?? 0) : (c.glyph[i] ?? SPACE))

/** The cells as a Raster takes them: base64 of little-endian u32 triplets, code point, foreground, background. */
export function packCells(c: Cells): string {
  const n = c.columns * c.rows
  const bytes = new Uint8Array(n * 12)
  const view = new DataView(bytes.buffer)
  for (let i = 0; i < n; i++) {
    view.setUint32(i * 12, codeAt(c, i), true)
    view.setUint32(i * 12 + 4, c.ink[i] ?? DEFAULT, true)
    view.setUint32(i * 12 + 8, c.ground, true)
  }
  const encode = (bytes as { toBase64?: () => string }).toBase64
  if (typeof encode === 'function') return encode.call(bytes)
  let text = ''
  for (let i = 0; i < bytes.length; i += 0x8000) text += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return btoa(text)
}

/** The rows as plain text, colors left out: what a test reads. */
export function rowsOf(c: Cells): string[] {
  const rows: string[] = []
  for (let r = 0; r < c.rows; r++) {
    let text = ''
    for (let k = 0; k < c.columns; k++) text += String.fromCodePoint(codeAt(c, r * c.columns + k))
    rows.push(text.replace(/\s+$/, ''))
  }
  return rows
}

type Ink = { ground: number; text: number; label: number; faint: number; line: number; accent: number; hot: number; red: number }

const rgb = (hex: string): number => Number.parseInt(hex.slice(1), 16)

function mix(a: number, b: number, t: number): number {
  if (a === DEFAULT || b === DEFAULT) return t < 0.5 ? a : b
  const part = (shift: number): number => Math.round(((a >> shift) & 255) + (((b >> shift) & 255) - ((a >> shift) & 255)) * t)
  return (part(16) << 16) | (part(8) << 8) | part(0)
}

function inkOf(setup: Setup): Ink {
  const p: Palette = setup.theme === 'light' ? LIGHT : DARK
  return {
    ground: rgb(p.ground),
    text: rgb(p.bone),
    label: rgb(p.ash),
    faint: rgb(p.dim),
    line: mix(rgb(p.line), rgb(p.dim), 0.5),
    accent: rgb(p.accent),
    hot: rgb(p.hot),
    red: rgb(p.red),
  }
}

const BEAM_MS = GLOW_MS / 2
const BEAT_MS = 400
const CORE_RX = 18
const CORE_RY = 9

const NODE = ['..XXXX..', '.X....X.', 'X......X', 'X......X', 'X......X', 'X......X', '.X....X.', '..XXXX..']
const NODE_USED = ['..XXXX..', '.X....X.', 'X......X', 'X..XX..X', 'X..XX..X', 'X......X', '.X....X.', '..XXXX..']
const NODE_FULL = ['..XXXX..', '.XXXXXX.', 'XXXXXXXX', 'XXXXXXXX', 'XXXXXXXX', 'XXXXXXXX', '.XXXXXX.', '..XXXX..']

function node(c: Cells, x: number, y: number, shape: readonly string[], color: number): void {
  shape.forEach((row, dy) => {
    for (let dx = 0; dx < row.length; dx++) if (row[dx] === 'X') dot(c, x - 4 + dx, y - 4 + dy, color)
  })
}

type Point = { x: number; y: number }
type Place = { id: StationId; x: number; y: number; isUpper: boolean; hasSpoke: boolean; along: (f: number) => Point; side: Point }

function ringOf(columns: number, rows: number): { cx: number; cy: number; mid: number; places: Place[] } {
  const n = STATIONS.length
  const W = columns * 2
  const H = rows * 4
  const mid = Math.floor(rows / 2)
  const cx = 2 * Math.round(columns / 2)
  const cy = mid * 4 + 2
  const longest = Math.max(...STATIONS.map(s => s.label.length)) + 4
  const ry = Math.min(cy, H - cy) - 8
  const rx = Math.max(CORE_RX + 12, Math.min(W / 2 - longest - 1, Math.round(ry * 1.6)))
  const places = STATIONS.map((s, i): Place => {
    const a = (i * 2 * Math.PI) / n
    const x = 2 * Math.round((cx + rx * Math.sin(a)) / 2)
    const y = 4 * Math.round((cy - ry * Math.cos(a)) / 4)
    const dx = x - cx
    const dy = y - cy
    const length = Math.hypot(dx, dy) || 1
    const from = 1 / Math.sqrt((dx / (CORE_RX + 3)) ** 2 + (dy / (CORE_RY + 3)) ** 2)
    const to = 1 - 6 / length
    const along = (f: number): Point => ({ x: cx + dx * (from + (to - from) * f), y: cy + dy * (from + (to - from) * f) })
    return { id: s.id, x, y, isUpper: Math.cos(a) > 0, hasSpoke: to > from, along, side: { x: -dy / length, y: dx / length } }
  })
  return { cx, cy, mid, places }
}

const isBad = (e: Entry): boolean => e.status === 'block' || e.status === 'err'

/** The map at now, on columns by rows cells: the stations in a ring around the core, a spoke to each, pulses on the spokes. */
export function paintBraille(board: Board, now: number, setup: Setup, columns: number, rows: number): Cells {
  const ink = inkOf(setup)
  const c = blank(columns, rows, ink.ground)
  const isStill = setup.motion === 'reduced'
  const recent = shownOf(board.entries)
  const { cx, cy, mid, places } = ringOf(columns, rows)
  const placeOf = (id: StationId): Place | undefined => places.find(p => p.id === id)

  const states = places.map(p => {
    const count = board.counts[p.id] ?? 0
    const own = recent.filter(e => e.station === p.id)
    const running = own.filter(e => e.status === 'run').length
    const latest = own[own.length - 1]
    const since = latest === undefined ? Infinity : now - (latest.endedAt ?? latest.startedAt)
    const alarm = own.filter(isBad).pop()
    const isAlarm = alarm !== undefined && now - (alarm.endedAt ?? alarm.startedAt) < ALARM_MS
    const isLit = running > 0 || since < GLOW_MS
    const isBeamed = running > 0 || own.some(e => now - e.startedAt < BEAM_MS)
    const worn = Math.min(1, Math.log2(1 + count) / 7)
    return { count, running, isAlarm, isLit, isBeamed, worn }
  })

  places.forEach((p, i) => {
    const st = states[i]
    if (st === undefined || !p.hasSpoke) return
    const color = st.isAlarm ? ink.red : st.isBeamed ? ink.hot : st.count > 0 ? mix(ink.line, ink.accent, 0.3 + 0.7 * st.worn) : ink.line
    const a = p.along(0)
    const b = p.along(1)
    line(c, a.x, a.y, b.x, b.y, color)
    if (st.worn > 0.45) line(c, a.x + p.side.x, a.y + p.side.y, b.x + p.side.x, b.y + p.side.y, color)
  })

  const pulse = (p: Place, f: number, isOutward: boolean, color: number): void => {
    if (!p.hasSpoke) return
    for (let k = 0; k < 5; k++) {
      const at = isOutward ? f - k * 0.045 : f + k * 0.045
      if (at < 0 || at > 1) continue
      const q = p.along(at)
      dot(c, q.x, q.y, color)
      if (k < 2) {
        dot(c, q.x + p.side.x, q.y + p.side.y, color)
        dot(c, q.x - p.side.x, q.y - p.side.y, color)
      }
    }
  }
  if (!isStill) {
    for (const e of recent.filter(x => x.endedAt !== undefined && x.from !== 'inbound' && now - x.endedAt < PULSE_MS).slice(-14)) {
      const p = placeOf(e.station)
      if (p !== undefined) pulse(p, 1 - (now - (e.endedAt ?? now)) / PULSE_MS, false, e.status === 'ok' ? ink.label : ink.red)
    }
    for (const e of recent.filter(x => now - x.startedAt < PULSE_MS).slice(-14)) {
      const p = placeOf(e.station)
      if (p === undefined) continue
      const f = (now - e.startedAt) / PULSE_MS
      const color = e.status === 'block' ? ink.red : ink.hot
      if (e.from === 'inbound') pulse(p, 1 - f, false, color)
      else pulse(p, f, true, color)
    }
  }

  const rest = recent.some(e => e.status === 'run') ? mix(ink.line, ink.accent, 0.6) : ink.line
  oval(c, cx, cy, CORE_RX, CORE_RY, () => rest)

  places.forEach((p, i) => {
    const st = states[i]
    if (st === undefined) return
    const color = st.isAlarm ? ink.red : st.isLit ? ink.hot : st.count > 0 ? mix(ink.line, ink.accent, 0.75) : ink.line
    node(c, p.x, p.y, st.running > 0 ? NODE_FULL : st.count > 0 ? NODE_USED : NODE, color)
    if (!isStill && st.running > 0 && Math.floor(now / BEAT_MS) % 2 === 0) oval(c, p.x - 0.5, p.y - 0.5, 6, 6, () => color, 2)
  })

  const centred = (text: string, row: number, color: number): void => write(c, Math.round(cx / 2 - text.length / 2), row, text, color)
  centred(setup.core, mid, ink.text)
  centred('coordinator', mid + 1, ink.label)

  places.forEach((p, i) => {
    const st = states[i]
    const s = STATIONS[i]
    if (st === undefined || s === undefined) return
    const faults = board.faults?.[p.id] ?? 0
    const name = `${s.label}${st.count > 0 ? ` ${st.count}` : ''}`
    const many = st.running > 1 ? ` x${st.running}` : ''
    const wrong = faults > 0 ? ` !${faults > 99 ? '99+' : faults}` : ''
    const width = name.length + many.length + wrong.length
    const row = p.isUpper ? p.y / 4 - 2 : p.y / 4 + 1
    const column = Math.max(0, Math.min(columns - width, Math.round(p.x / 2 - width / 2)))
    write(c, column, row, name, st.isAlarm ? ink.red : st.isLit ? ink.text : st.count > 0 ? ink.label : ink.faint)
    write(c, column + name.length, row, many, ink.hot)
    write(c, column + name.length + many.length, row, wrong, ink.red)
  })
  return c
}

/** The quickest the map is painted again. */
export const FRAME_MS = 125
/** What never ends by itself moves freely this long after the map last changed, then gets a frame every five seconds. */
export const ENDLESS_FOR_MS = 600_000
const ENDLESS_LATER_MS = 5000

/** How long until the map next looks different, in ms, or undefined if it will not until the board changes. */
export function nextFrameIn(board: Board, now: number, setup: Setup, sinceDrawn = 0): number | undefined {
  const recent = shownOf(board.entries)
  const isStill = setup.motion === 'reduced'
  let soonest = Infinity
  const until = (moment: number): void => {
    if (moment > now) soonest = Math.min(soonest, moment - now)
  }
  for (const e of recent) {
    const last = e.endedAt ?? e.startedAt
    until(e.startedAt + BEAM_MS)
    until(last + GLOW_MS)
    if (isBad(e)) until(last + ALARM_MS)
    if (isStill) continue
    const isFlying = now - e.startedAt < PULSE_MS || (e.endedAt !== undefined && e.from !== 'inbound' && now - e.endedAt < PULSE_MS)
    if (isFlying) soonest = Math.min(soonest, FRAME_MS)
  }
  if (!isStill && recent.some(e => e.status === 'run')) soonest = Math.min(soonest, sinceDrawn >= ENDLESS_FOR_MS ? ENDLESS_LATER_MS : BEAT_MS - (now % BEAT_MS))
  return soonest === Infinity ? undefined : Math.max(FRAME_MS, soonest)
}
