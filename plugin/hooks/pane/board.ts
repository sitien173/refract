// The board: what the map shows, kept in the session's state. Adapted from lot-map hooks/board.ts (MIT).
import { atom, read, update } from 'claude-code'
import type { EngineInterface } from 'claude-code'

import type { Board, Entry, StationId, Status } from '../../types'

const KEEP = 80

// Change the tag when a field of Entry or Board changes: it declines what an earlier version stored.
const board = atom({ plugin: 'refract', key: 'board' } as const, { entries: [], counts: {} } as Board, { shape: 'board-1' })

export function readBoard($: EngineInterface): Promise<Board> {
  return read($, board)
}

export function change($: EngineInterface, by: (b: Board) => Board): Promise<unknown> {
  return update($, board, by)
}

/** Whatever goes wrong on the map must never reach the tool, the turn or the conversation. */
export async function quietly<T>(work: () => Promise<T>): Promise<T | undefined> {
  try {
    return await work()
  } catch {
    return undefined
  }
}

let made = 0
const newId = (now: number): string => `${now.toString(36)}-${(made++).toString(36)}-${Math.random().toString(36).slice(2, 7)}`

const isFault = (status: Status): boolean => status === 'err' || status === 'block'
const oneMore = (faults: Board['faults'], station: StationId): Board['faults'] => ({ ...faults, [station]: (faults?.[station] ?? 0) + 1 })

/** The newest entries, and every entry whose job still runs. */
export const kept = (entries: Entry[]): Entry[] => {
  const from = entries.length - KEEP
  if (from <= 0) return entries
  return entries.filter((e, i) => i >= from || (e.status === 'run' && e.job !== undefined))
}

export type Start = { station: StationId; label: string; from?: Entry['from']; status?: Status; job?: string; uncounted?: boolean }

export async function begin($: EngineInterface, start: Start): Promise<void> {
  await quietly(async () => {
    const now = await $.clock.now()
    const entry: Entry = {
      id: newId(now),
      station: start.station,
      label: start.label,
      from: start.from ?? 'core',
      startedAt: now,
      status: start.status ?? 'run',
      ...(start.status !== undefined ? { endedAt: now } : {}),
      ...(start.job !== undefined ? { job: start.job } : {}),
    }
    await update($, board, b => ({
      ...b,
      entries: kept([...b.entries, entry]),
      counts: start.uncounted ? b.counts : { ...b.counts, [entry.station]: (b.counts[entry.station] ?? 0) + 1 },
      ...(isFault(entry.status) && entry.station !== 'you' ? { faults: oneMore(b.faults, entry.station) } : {}),
    }))
  })
}

/** Closes every running entry of a job, as a fault when the job failed or was cancelled. */
export async function finishJob($: EngineInterface, job: string, status: Status): Promise<void> {
  await quietly(async () => {
    const now = await $.clock.now()
    await update($, board, b => {
      const open = new Set(b.entries.filter(e => e.job === job && e.status === 'run'))
      if (open.size === 0) return b
      let faults = b.faults
      if (isFault(status)) for (const e of open) faults = oneMore(faults, e.station)
      return { ...b, faults, entries: b.entries.map(e => (open.has(e) ? { ...e, status, endedAt: now } : e)) }
    })
  })
}

/** The jobs the map still shows as running. */
export const runningJobs = (b: Board): string[] => [...new Set(b.entries.filter(e => e.status === 'run' && e.job !== undefined).map(e => e.job as string))]

/** The station a job's first entry stands on, for a later answer or question. */
export const stationOfJob = (b: Board, job: string): Entry['station'] | undefined => b.entries.find(e => e.job === job && e.station !== 'plan' && e.station !== 'execute' && e.station !== 'verify')?.station
