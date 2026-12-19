// The pane's options made ready to use. Whatever is missing or malformed counts as not set.

export type Setup = {
  theme: 'auto' | 'dark' | 'light'
  motion: 'full' | 'reduced'
  terminalView: 'text' | 'braille'
  /** The daemon's base URL for transcript reads, or undefined when refract_url is not on loopback. */
  base: string | undefined
  /** The word in the core of the map. */
  core: string
}

const DEFAULT_URL = 'http://127.0.0.1:8765/mcp'

const pick = <T extends string>(value: unknown, allowed: readonly T[], fallback: T): T =>
  typeof value === 'string' && (allowed as readonly string[]).includes(value) ? (value as T) : fallback

const isLoopback = (host: string): boolean => host === 'localhost' || host === '[::1]' || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host)

/** The dashboard base for a refract_url: its scheme, host, port and path without the trailing /mcp. Loopback only. */
export function baseOf(url: unknown): string | undefined {
  const raw = typeof url === 'string' && url.trim() !== '' ? url.trim() : DEFAULT_URL
  const parts = /^(https?):\/\/(\[[^\]/]+\]|[^/:?#@]+)(:\d{1,5})?(\/[^?#]*)?$/i.exec(raw)
  if (parts === null) return undefined
  const host = (parts[2] ?? '').toLowerCase()
  if (!isLoopback(host)) return undefined
  const path = (parts[4] ?? '').replace(/\/+$/, '').replace(/\/mcp$/i, '')
  return `${(parts[1] ?? 'http').toLowerCase()}://${host}${parts[3] ?? ''}${path}`
}

export function setupFrom(options: unknown): Setup {
  const o = (options !== null && typeof options === 'object' ? options : {}) as Record<string, unknown>
  return {
    theme: pick(o.theme, ['auto', 'dark', 'light'] as const, 'auto'),
    motion: pick(o.motion, ['full', 'reduced'] as const, 'full'),
    terminalView: pick(o.terminalView, ['text', 'braille'] as const, 'text'),
    base: baseOf(o.refract_url),
    core: 'REFRACT',
  }
}
