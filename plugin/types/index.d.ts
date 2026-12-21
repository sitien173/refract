// The state contract of the Refract pane. Adapted from lot-map (MIT, see hooks/pane/LICENSE-lot-map).
export type StationId = 'you' | 'plan' | 'advise' | 'execute' | 'worker' | 'verify' | 'review' | 'general'

export type Status = 'run' | 'ok' | 'err' | 'block'

/** One event on the map. A label carries an agent name and a job id prefix, never transcript text. */
export type Entry = {
  id: string
  station: StationId
  label: string
  /** Where the pulse starts: the core, or the station itself for a signal coming in. */
  from: 'core' | 'inbound'
  startedAt: number
  endedAt?: number
  status: Status
  /** The Refract job the entry follows; the entry closes when the job ends. */
  job?: string
}

export type Board = {
  entries: Entry[]
  counts: Partial<Record<StationId, number>>
  faults?: Partial<Record<StationId, number>>
  /** The job whose transcript the pane shows; absent, the newest active job. */
  selected?: string
  /** The person closed the pane in this session; it stays closed until /refract-pane. */
  closed?: boolean
}

declare module 'claude-code' {
  interface PluginState {
    refract: { board: Shaped<Board> }
  }
}
