// The braille map above the rows in a terminal, and the loop that keeps it moving between drawings.
// Adapted from lot-map hooks/terminal.tsx (MIT).
import type { EngineInterface, RenderElement, RenderInputOf } from 'claude-code'

import type { Board } from '../../types'
import { brailleSize, nextFrameIn, packCells, paintBraille } from './braille'
import type { Setup } from './setup'

const MAP_KEY = 'map'

/** COLORFGBG background numbers that mean a light terminal. */
const LIGHT_BACKGROUNDS = new Set([7, 9, 10, 11, 12, 13, 14, 15])

/** Light or dark by the terminal's COLORFGBG, or undefined where it says nothing. */
export function schemeFrom(colorFgBg: string | undefined): 'light' | 'dark' | undefined {
  const last = (colorFgBg ?? '').trim().split(';').pop() ?? ''
  if (!/^\d{1,3}$/.test(last)) return undefined
  return LIGHT_BACKGROUNDS.has(Number(last)) ? 'light' : 'dark'
}

export type Braille = {
  setup: Setup
  shown: { board: Board; pane: string; columns: number; rows: number; drawnAt: number } | undefined
  timer: { cancel: () => void } | undefined
  isSchemeUnknown: boolean
}

/** The terminal's braille map for this setup, or none unless terminalView is braille. */
export function terminalBraille(setup: Setup): Braille | undefined {
  if (setup.terminalView !== 'braille') return undefined
  return { setup: { ...setup, theme: setup.theme === 'auto' ? 'dark' : setup.theme }, shown: undefined, timer: undefined, isSchemeUnknown: setup.theme === 'auto' }
}

function schedule($: EngineInterface, braille: Braille, delay: number | undefined): void {
  braille.timer?.cancel()
  braille.timer = undefined
  if (delay === undefined) return
  try {
    braille.timer = $.clock.after(delay, () => void frame($, braille).catch(() => undefined))
  } catch {
    // No timer: the map stays still.
  }
}

async function settleScheme($: EngineInterface, braille: Braille): Promise<void> {
  if (!braille.isSchemeUnknown) return
  braille.isSchemeUnknown = false
  try {
    const scheme = schemeFrom(await $.env.get('COLORFGBG'))
    if (scheme !== undefined) braille.setup = { ...braille.setup, theme: scheme }
  } catch {
    // Nothing to read: the map stays dark.
  }
}

/** The braille map above the rows for this board; its loop then keeps it moving. None in a pane too small to read it in. */
export async function drawBraille($: EngineInterface, e: RenderInputOf<'Pane', 'terminal'>, board: Board, now: number, braille: Braille): Promise<RenderElement | undefined> {
  await settleScheme($, braille)
  const size = brailleSize(e.props.bodyColumns, e.props.scroll.bodyRows)
  if (size === undefined) {
    braille.shown = undefined
    return undefined
  }
  const { Raster } = $.ui.resolve(e)
  braille.shown = { board, pane: e.requestId, ...size, drawnAt: now }
  schedule($, braille, nextFrameIn(board, now, braille.setup))
  return <Raster key={MAP_KEY} columns={size.columns} rows={size.rows} cells={packCells(paintBraille(board, now, braille.setup, size.columns, size.rows))} />
}

async function frame($: EngineInterface, braille: Braille): Promise<void> {
  braille.timer = undefined
  const shown = braille.shown
  if (shown === undefined) return
  const now = await $.clock.now()
  const cells = packCells(paintBraille(shown.board, now, braille.setup, shown.columns, shown.rows))
  const sent = await $.ui.blit({ requestId: shown.pane, key: MAP_KEY, cells, columns: shown.columns, rows: shown.rows })
  if (sent.deny !== undefined) {
    if (braille.shown === shown) braille.shown = undefined
    return
  }
  if (braille.shown !== shown) return
  const next = nextFrameIn(shown.board, now, braille.setup, now - shown.drawnAt)
  const spent = (await $.clock.now()) - now
  schedule($, braille, next === undefined ? undefined : Math.round(Math.max(next - spent, next / 3)))
}
