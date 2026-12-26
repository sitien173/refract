// The stations of the Refract map: You, the three gates, and the agents beside the gate each serves.
import type { StationId } from '../../types'

function ring(x: number, y: number, r: number): string {
  return `M${x - r} ${y}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0`
}

/** The ring, clockwise from the top. Icons are stroke paths around the node's middle. */
export const STATIONS: { id: StationId; label: string; icon: string }[] = [
  { id: 'you', label: 'You', icon: `${ring(0, -3.6, 3.4)}M-6.5 8c0-4 3-6.2 6.5-6.2s6.5 2.2 6.5 6.2` },
  { id: 'plan', label: 'Plan', icon: 'M-6.5 -6h13M-6.5 -1h13M-6.5 4h9' },
  { id: 'advise', label: 'advise', icon: `${ring(0, -2, 5)}M-2.5 5h5M-1.5 7.5h3` },
  { id: 'execute', label: 'Execute', icon: 'M-4 -7l10 7l-10 7z' },
  { id: 'worker', label: 'worker', icon: 'M-5.5 -8h7.5l3.5 3.5v12.5h-11zM2 -8v3.5h3.5' },
  { id: 'verify', label: 'Review', icon: 'M-7 0l4.5 4.5l9.5 -9.5' },
  { id: 'review', label: 'review', icon: `${ring(-1.5, -1.5, 5.5)}M2.5 2.5l5 5` },
  { id: 'general', label: 'general', icon: `M0 -4v3.5M0 -.5L-6 4M0 -.5L6 4${ring(0, -6, 2.1)}${ring(-6.5, 5.5, 2.1)}${ring(6.5, 5.5, 2.1)}` },
]

export const labelOf = (id: StationId): string => STATIONS.find(s => s.id === id)?.label ?? id

/**
 * The agent's station and the gate it serves. A host agent name such as `refract-worker-x` or `review-subagent` counts
 * as its first role word. An agent the plugin does not name stands on general.
 */
export function stationsOf(agent: string): { agent: StationId; gate: StationId | undefined } {
  const role = agent.split('-').find(word => word === 'worker' || word === 'review' || word === 'reviewer')
  switch (role ?? agent) {
    case 'advise':
      return { agent: 'advise', gate: 'plan' }
    case 'worker':
      return { agent: 'worker', gate: 'execute' }
    case 'review':
    case 'reviewer':
      return { agent: 'review', gate: 'verify' }
    default:
      return { agent: 'general', gate: undefined }
  }
}
