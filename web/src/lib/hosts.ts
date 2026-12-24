// Where a ticket runs: its remote host, and whether the daemon sees that host.
// Pure, so the ticket page and the list read it the same way.

import type { HostView, Ticket } from './api/types'

/** `unknown`: the host has not said hello since the daemon started. */
export type HostStatus = 'online' | 'offline' | 'unknown'

export interface TicketHost {
  name: string
  /** Absent while the list of hosts is still loading, so nothing reads "unknown" too early. */
  status?: HostStatus
  /** The host's platform, when the daemon knows the host. */
  platform?: string
}

/**
 * The host a ticket runs on, or `null` for a ticket on the daemon's own
 * machine (always the case with hosts disabled). `hosts` is `GET /api/hosts`,
 * `undefined` while it loads.
 */
export function ticketHost(
  ticket: Pick<Ticket, 'host'>,
  hosts: HostView[] | undefined,
): TicketHost | null {
  const name = ticket.host
  if (!name) return null
  if (!hosts) return { name }
  const known = hosts.find((h) => h.name === name)
  if (!known) return { name, status: 'unknown' }
  return { name, status: known.online ? 'online' : 'offline', platform: known.platform }
}

/** What is wrong with the host, in words, or `null` when nothing is. */
export function hostProblem(host: TicketHost | null): string | null {
  switch (host?.status) {
    case 'offline':
      return 'offline'
    case 'unknown':
      return 'unknown since the daemon started'
    default:
      return null
  }
}

/** A lost host matters while the ticket still runs; a finished ticket only keeps its name. */
export function hostProblemTone(terminal: boolean): 'warning' | 'muted' {
  return terminal ? 'muted' : 'warning'
}
