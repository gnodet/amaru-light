import { describe, expect, it } from 'vitest'
import type { HostView } from './api/types'
import { hostProblem, hostProblemTone, ticketHost } from './hosts'

const hosts: HostView[] = [
  { name: 'build-mac', platform: 'macos-aarch64', online: true, tickets: [1], slots: 1 },
  { name: 'old-linux', platform: 'linux-x86_64', online: false, tickets: [], slots: 1 },
]

describe('ticketHost', () => {
  it('is null for a ticket without a host, loaded or not', () => {
    expect(ticketHost({}, hosts)).toBeNull()
    expect(ticketHost({ host: null }, [])).toBeNull()
    expect(ticketHost({ host: null }, undefined)).toBeNull()
  })

  it('names an online host with its platform', () => {
    const host = ticketHost({ host: 'build-mac' }, hosts)
    expect(host).toEqual({ name: 'build-mac', status: 'online', platform: 'macos-aarch64' })
    expect(hostProblem(host)).toBeNull()
  })

  it('says a listed host that went away is offline', () => {
    const host = ticketHost({ host: 'old-linux' }, hosts)
    expect(host?.status).toBe('offline')
    expect(hostProblem(host)).toBe('offline')
  })

  it('says a host the daemon has not seen since it started is unknown', () => {
    const host = ticketHost({ host: 'gone' }, hosts)
    expect(host).toEqual({ name: 'gone', status: 'unknown' })
    expect(hostProblem(host)).toBe('unknown since the daemon started')
    // Hosts disabled since: the daemon lists none.
    expect(ticketHost({ host: 'gone' }, [])?.status).toBe('unknown')
  })

  it('gives only the name while the hosts load', () => {
    const host = ticketHost({ host: 'build-mac' }, undefined)
    expect(host).toEqual({ name: 'build-mac' })
    expect(hostProblem(host)).toBeNull()
  })
})

describe('hostProblemTone', () => {
  it('warns for a ticket in progress and stays muted for a finished one', () => {
    expect(hostProblemTone(false)).toBe('warning')
    expect(hostProblemTone(true)).toBe('muted')
  })
})
