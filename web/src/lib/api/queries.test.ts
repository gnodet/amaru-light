import { environmentManager, QueryClient, QueryObserver } from '@tanstack/react-query'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import type { QueryObserverOptions } from '@tanstack/react-query'
import type { TicketEvents } from './types'

const mockGet = vi.fn()
vi.mock('@/lib/api/client', () => ({
  api: { get: (...args: unknown[]) => mockGet(...args) },
  ApiError: class extends Error {},
}))

// Import after the mock is in place.
const {
  accountStatusQuery,
  askUnchecked,
  eventsQuery,
  installQuery,
  loginQuery,
  loadOlderEvents,
  keys,
} = await import('./queries')
const { liveStatus } = await import('./live')
const { followStatus } = await import('./notices')

const ev = (id: number) => ({ id, at: '2026-01-01T00:00:00Z', kind: 'STATE', payload: {} })

// The queryFn ignores its context; cast to satisfy the typed signature.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const callQueryFn = (id: number) => eventsQuery(client, id).queryFn!(undefined as any)

let client: QueryClient

beforeEach(() => {
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  mockGet.mockReset()
})

afterEach(() => {
  vi.useRealTimers()
  liveStatus.set('connecting')
  environmentManager.setIsServer(() => defaultIsServer)
})

// The tests run on `environment: 'node'`, where query-core sees no `window`
// and takes itself for a server: it then schedules no refetch timer at all,
// and every `refetchInterval` test would pass whatever the option says. Tell
// it this is a browser for the tests below.
const defaultIsServer = environmentManager.isServer()
const inTheBrowser = () => environmentManager.setIsServer(() => false)

/** How many times a query fetched over `ms`, polling as the page does. */
async function fetchesOver<T, K extends readonly unknown[]>(
  options: QueryObserverOptions<T, Error, T, T, K>,
  ms: number,
) {
  inTheBrowser()
  vi.useFakeTimers()
  const observer = new QueryObserver(client, options)
  const stop = observer.subscribe(() => {})
  await vi.advanceTimersByTimeAsync(0)
  const onMount = mockGet.mock.calls.length
  await vi.advanceTimersByTimeAsync(ms)
  stop()
  return { onMount, total: mockGet.mock.calls.length }
}

/**
 * A person waits for the output of an install or a sign-in. The daemon's
 * notices bring it; without them, only polling does.
 */
it('the output of a running command polls only while no notices come', async () => {
  const running = {
    view: { running: true, output: '', exit: null, started_at: '' },
    diagnosis: null,
  }
  mockGet.mockResolvedValue(running)
  liveStatus.set('live')
  const live = await fetchesOver(installQuery('claude', running), 10_000)
  expect(live.total).toBe(0)
  liveStatus.set('polling')
  const polling = await fetchesOver(installQuery('codex', running), 10_000)
  expect(polling.total).toBeGreaterThan(3)
})

it('a command that runs when the notices stop is polled until they come back', async () => {
  const running = { running: true, output: '', exit: null, started_at: '' }
  mockGet.mockResolvedValue(running)
  liveStatus.set('live')
  inTheBrowser()
  vi.useFakeTimers()
  const unfollow = followStatus(client)
  const stop = new QueryObserver(client, loginQuery('a1', running)).subscribe(() => {})
  await vi.advanceTimersByTimeAsync(10_000)
  expect(mockGet).not.toHaveBeenCalled()
  liveStatus.set('polling')
  await vi.advanceTimersByTimeAsync(10_000)
  expect(mockGet.mock.calls.length).toBeGreaterThan(3)
  liveStatus.set('live')
  await vi.advanceTimersByTimeAsync(2_000)
  const before = mockGet.mock.calls.length
  await vi.advanceTimersByTimeAsync(10_000)
  expect(mockGet.mock.calls.length).toBe(before)
  stop()
  unfollow()
})

it('asks again until every event since the last seen one is there', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), { events: [ev(1)], has_more: false })
  const full = Array.from({ length: 1_000 }, (_, i) => ev(i + 2))
  mockGet.mockResolvedValueOnce({ events: full, has_more: false })
  mockGet.mockResolvedValueOnce({ events: [ev(1_002)], has_more: false })
  const result = await callQueryFn(7)
  expect(mockGet).toHaveBeenLastCalledWith('/api/tickets/7/events?after=1001')
  expect(result.events.map((e) => e.id)).toEqual(Array.from({ length: 1_002 }, (_, i) => i + 1))
})

it('initial load fetches the last page', async () => {
  const page: TicketEvents = { events: [ev(1), ev(2)], has_more: false }
  mockGet.mockResolvedValueOnce(page)
  const result = await callQueryFn(7)
  expect(mockGet).toHaveBeenCalledWith('/api/tickets/7/events?limit=200')
  expect(result).toEqual(page)
})

it('poll appends new events after the last seen id', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), {
    events: [ev(1), ev(2)],
    has_more: false,
  })
  mockGet.mockResolvedValueOnce({ events: [ev(3)], has_more: false })
  const result = await callQueryFn(7)
  expect(mockGet).toHaveBeenCalledWith('/api/tickets/7/events?after=2')
  expect(result.events.map((e) => e.id)).toEqual([1, 2, 3])
})

it('empty poll returns latest from cache — no false "New events"', async () => {
  const prev: TicketEvents = { events: [ev(1), ev(2)], has_more: false }
  client.setQueryData(keys.events(7), prev)
  mockGet.mockResolvedValueOnce({ events: [], has_more: false })
  const result = await callQueryFn(7)
  expect(result).toBe(prev)
})

it('empty poll preserves a concurrent cache update', async () => {
  const prev: TicketEvents = { events: [ev(5)], has_more: false }
  client.setQueryData(keys.events(7), prev)
  const withOlder: TicketEvents = {
    events: [ev(1), ev(2), ev(5)],
    has_more: false,
  }
  mockGet.mockImplementation(async () => {
    client.setQueryData(keys.events(7), withOlder)
    return { events: [], has_more: false } as TicketEvents
  })
  const result = await callQueryFn(7)
  expect(result).toEqual(withOlder)
})

it('poll preserves has_more from cache', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), {
    events: [ev(3), ev(4), ev(5)],
    has_more: true,
  })
  mockGet.mockResolvedValueOnce({ events: [ev(6)], has_more: false })
  const result = await callQueryFn(7)
  expect(result.has_more).toBe(true)
  expect(result.events.map((e) => e.id)).toEqual([3, 4, 5, 6])
})

it('loadOlderEvents prepends older page and updates has_more', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), {
    events: [ev(3), ev(4), ev(5)],
    has_more: true,
  })
  mockGet.mockResolvedValueOnce({ events: [ev(1), ev(2)], has_more: false })
  await loadOlderEvents(client, 7)
  expect(mockGet).toHaveBeenCalledWith('/api/tickets/7/events?before=3&limit=200')
  const data = client.getQueryData<TicketEvents>(keys.events(7))!
  expect(data.events.map((e) => e.id)).toEqual([1, 2, 3, 4, 5])
  expect(data.has_more).toBe(false)
})

it('loadOlderEvents is a no-op when has_more is false', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), {
    events: [ev(1)],
    has_more: false,
  })
  await loadOlderEvents(client, 7)
  expect(mockGet).not.toHaveBeenCalled()
})

it('loadOlderEvents is a no-op when cache is empty', async () => {
  await loadOlderEvents(client, 7)
  expect(mockGet).not.toHaveBeenCalled()
})

it('poll after loadOlderEvents keeps prepended events', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), {
    events: [ev(3), ev(4), ev(5)],
    has_more: true,
  })
  // loadOlderEvents prepends [1,2] and sets has_more to false.
  mockGet.mockResolvedValueOnce({ events: [ev(1), ev(2)], has_more: false })
  await loadOlderEvents(client, 7)

  // A poll reads prev (which now has [1..5]), fetches after=5, gets [6].
  // It re-reads latest from cache (still [1..5]) and merges.
  mockGet.mockResolvedValueOnce({ events: [ev(6)], has_more: false })
  const result = await callQueryFn(7)
  expect(result.events.map((e) => e.id)).toEqual([1, 2, 3, 4, 5, 6])
  expect(result.has_more).toBe(false)
})

it('concurrent loadOlderEvents and poll merge correctly', async () => {
  client.setQueryData<TicketEvents>(keys.events(7), {
    events: [ev(3), ev(4), ev(5)],
    has_more: true,
  })

  // The poll reads prev=[3,4,5] and fires api.get(after=5).
  // Meanwhile loadOlderEvents updates cache to [1,2,3,4,5].
  // When the poll's api.get resolves, it re-reads latest=[1,2,3,4,5] and appends [6].
  let resolvePoll!: (v: TicketEvents) => void
  const pollPromise = new Promise<TicketEvents>((r) => {
    resolvePoll = r
  })

  mockGet.mockImplementation((url: string) => {
    if (url.includes('after=')) return pollPromise
    // loadOlderEvents fetch
    return Promise.resolve({ events: [ev(1), ev(2)], has_more: false })
  })

  // Start the poll (it will suspend on the api.get call).
  const pollResult = callQueryFn(7)

  // While the poll is in flight, loadOlderEvents completes and updates the cache.
  await loadOlderEvents(client, 7)
  expect(client.getQueryData<TicketEvents>(keys.events(7))!.events.map((e) => e.id)).toEqual([
    1, 2, 3, 4, 5,
  ])

  // Now the poll's fetch resolves with new event 6.
  resolvePoll({ events: [ev(6)], has_more: false })
  const result = await pollResult

  // The poll re-reads latest from cache (which loadOlderEvents updated) and appends.
  expect(result.events.map((e) => e.id)).toEqual([1, 2, 3, 4, 5, 6])
})

/**
 * The profile dialog and the project settings pick accounts from the list,
 * which the daemon only fills from a status: a status the page fetches puts
 * the identity it found into the list, so they show it without a reload.
 */
it('a status puts who the account is signed in as into the list of accounts', async () => {
  const who = { email: 'person@example.com', organization: 'Example Org' }
  client.setQueryData(keys.accounts, [
    { id: 'work', identity: null },
    { id: 'home', identity: { email: 'other@example.com' } },
  ])
  mockGet.mockResolvedValueOnce({ signed_in: true, detail: '', identity: who })
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  await accountStatusQuery('work', true).queryFn!({ client } as any)
  expect(client.getQueryData(keys.accounts)).toEqual([
    { id: 'work', identity: who, identity_checked: true },
    { id: 'home', identity: { email: 'other@example.com' } },
  ])
  mockGet.mockResolvedValueOnce({ signed_in: false, detail: 'Not logged in' })
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  await accountStatusQuery('work', true).queryFn!({ client } as any)
  expect(client.getQueryData<{ identity: unknown }[]>(keys.accounts)?.[0]?.identity).toBeNull()
})

/**
 * The daemon forgets identities when it restarts. A list refetched then (on
 * window focus) comes back without them, while the status the page asked
 * before is still cached and never stale: the page asks it again, once, and
 * the line comes back.
 */
it('a list that comes back unchecked asks the status again, once', async () => {
  const who = { email: 'person@example.com' }
  client.setQueryData(keys.accountStatus('work'), { signed_in: true, detail: '', identity: who })
  const refetched = [
    { id: 'work', identity: null, identity_checked: false },
    { id: 'home', identity: null, identity_checked: true },
    { id: 'gone', error: 'no runtime', identity_checked: false },
  ]
  client.setQueryData(keys.accounts, refetched)
  mockGet.mockResolvedValue({ signed_in: true, detail: '', identity: who })
  await Promise.all([
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    askUnchecked(client, refetched as any),
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    askUnchecked(client, refetched as any),
  ])
  expect(mockGet.mock.calls).toEqual([['/api/accounts/work/status']])
  const list = client.getQueryData<typeof refetched>(keys.accounts)
  expect(list?.[0]).toEqual({ id: 'work', identity: who, identity_checked: true })
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  await askUnchecked(client, list as any)
  expect(mockGet).toHaveBeenCalledTimes(1)
})
