import {
  environmentManager,
  InfiniteQueryObserver,
  MutationObserver,
  QueryClient,
  QueryObserver,
} from '@tanstack/react-query'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { QueryObserverOptions } from '@tanstack/react-query'
import type { NotificationPages } from '@/lib/notifications'
import type { Notification, NotificationPage, TicketEvents } from './types'

const mockGet = vi.fn()
const mockPost = vi.fn()
vi.mock('@/lib/api/client', () => ({
  api: {
    get: (...args: unknown[]) => mockGet(...args),
    post: (...args: unknown[]) => mockPost(...args),
  },
  ApiError: class extends Error {},
}))
const mockToast = vi.fn()
vi.mock('@/components/ui/toast', () => ({
  toast: { error: (...args: unknown[]) => mockToast(...args) },
}))

// Import after the mock is in place.
const {
  eventsQuery,
  installQuery,
  loginQuery,
  loadOlderEvents,
  keys,
  newestNotification,
  notificationsQuery,
  readAllNotificationsMutation,
  readNotificationMutation,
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
  mockPost.mockReset()
  mockToast.mockReset()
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

const note = (id: number, over: Partial<Notification> = {}): Notification => ({
  id,
  subject: `ticket:${id}:attention`,
  source: `event:${id}`,
  kind: 'approval',
  severity: 'action_required',
  title: `Approval ${id}`,
  description: null,
  ticket_id: id,
  run_id: null,
  step_id: null,
  cron_job_id: null,
  repo: 'acme/widgets',
  count: 1,
  created_at: '2026-12-01T10:00:00Z',
  updated_at: '2026-12-01T10:00:00Z',
  read_at: null,
  resolved_at: null,
  ...over,
})

const cached = (items: Notification[], unread: number): NotificationPages => ({
  pages: [{ notifications: items, unread, next_before: null }],
  pageParams: [null],
})

const list = (filter: 'all' | 'errors') =>
  client.getQueryData<NotificationPages>(keys.notificationList(filter))

const readIds = (data: NotificationPages | undefined) =>
  data?.pages.flatMap((p) => p.notifications.filter((n) => n.read_at).map((n) => n.id))

/** A promise the test settles. */
function later<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('notifications', () => {
  it('a list asks by filter, then for older with next_before', async () => {
    const first: NotificationPage = { notifications: [note(9)], next_before: 9, unread: 1 }
    const second: NotificationPage = { notifications: [note(8)], next_before: null, unread: 1 }
    mockGet.mockResolvedValueOnce(first).mockResolvedValueOnce(second)
    const observer = new InfiniteQueryObserver(client, notificationsQuery('errors'))
    const stop = observer.subscribe(() => {})
    await vi.waitFor(() => expect(observer.getCurrentResult().data).toBeDefined())
    expect(mockGet).toHaveBeenLastCalledWith('/api/notifications?filter=errors&limit=30')
    expect(observer.getCurrentResult().hasNextPage).toBe(true)
    await observer.fetchNextPage()
    expect(mockGet).toHaveBeenLastCalledWith('/api/notifications?filter=errors&limit=30&before=9')
    expect(observer.getCurrentResult().hasNextPage).toBe(false)
    stop()
  })

  it('each filter asks the daemon for its own list', async () => {
    mockGet.mockResolvedValue({ notifications: [], next_before: null, unread: 0 })
    for (const filter of ['all', 'action_required', 'errors', 'activity'] as const) {
      await client.fetchInfiniteQuery(notificationsQuery(filter))
      expect(mockGet).toHaveBeenLastCalledWith(`/api/notifications?filter=${filter}&limit=30`)
    }
  })

  it('reading one shows at once in every list, and goes back with a toast if it fails', async () => {
    client.setQueryData(keys.notificationList('all'), cached([note(3), note(2)], 2))
    client.setQueryData(
      keys.notificationList('errors'),
      cached([note(1, { severity: 'error' })], 2),
    )
    const sent = later<Notification>()
    mockPost.mockReturnValueOnce(sent.promise)
    const done = new MutationObserver(client, readNotificationMutation(client))
      .mutate(2)
      .catch(() => {})
    await vi.waitFor(() => expect(mockPost).toHaveBeenCalledWith('/api/notifications/2/read'))
    expect(readIds(list('all'))).toEqual([2])
    expect(list('all')?.pages[0]?.unread).toBe(1)
    // The count is of every filter, even of a list without the item.
    expect(list('errors')?.pages[0]?.unread).toBe(1)

    sent.reject(new Error('boom'))
    await done
    expect(readIds(list('all'))).toEqual([])
    expect(list('all')?.pages[0]?.unread).toBe(2)
    expect(list('errors')?.pages[0]?.unread).toBe(2)
    expect(mockToast).toHaveBeenCalledWith('Could not mark the notification as read', 'boom')
  })

  it('mark all leaves unread what arrives while it is sent', async () => {
    // The daemon: what it has, and what it marks read.
    let server = [note(5), note(4)]
    const answer = (): NotificationPage => ({
      notifications: server.toSorted((a, b) => b.id - a.id),
      next_before: null,
      unread: server.filter((n) => !n.read_at).length,
    })
    mockGet.mockImplementation(() => Promise.resolve(answer()))
    const observer = new InfiniteQueryObserver(client, notificationsQuery('all'))
    const stop = observer.subscribe(() => {})
    await vi.waitFor(() => expect(observer.getCurrentResult().data).toBeDefined())

    const upTo = newestNotification(client)
    expect(upTo).toBe(5)
    const sent = later<{ unread: number }>()
    mockPost.mockReturnValueOnce(sent.promise)
    const done = new MutationObserver(client, readAllNotificationsMutation(client)).mutate(upTo!)
    await vi.waitFor(() =>
      expect(mockPost).toHaveBeenCalledWith('/api/notifications/read', { up_to: 5 }),
    )
    expect(readIds(list('all'))).toEqual([5, 4])
    expect(list('all')?.pages[0]?.unread).toBe(0)

    // A new one arrives, and its notice loads the list, before the daemon
    // has marked anything.
    server = [...server, note(6)]
    await client.invalidateQueries({ queryKey: keys.notifications })
    server = server.map((n) => (n.id <= 5 ? { ...n, read_at: '2026-12-01T11:00:00Z' } : n))
    sent.resolve({ unread: 1 })
    await done
    await vi.waitFor(() => expect(readIds(list('all'))).toEqual([5, 4]))
    expect(list('all')?.pages[0]?.notifications[0]).toMatchObject({ id: 6, read_at: null })
    expect(list('all')?.pages[0]?.unread).toBe(1)
    stop()
  })

  it('mark all goes back with a toast if it fails', async () => {
    client.setQueryData(keys.notificationList('all'), cached([note(5), note(4)], 2))
    mockPost.mockRejectedValueOnce(new Error('down'))
    await new MutationObserver(client, readAllNotificationsMutation(client))
      .mutate(5)
      .catch(() => {})
    expect(readIds(list('all'))).toEqual([])
    expect(list('all')?.pages[0]?.unread).toBe(2)
    expect(mockToast).toHaveBeenCalledWith('Could not mark the notifications as read', 'down')
  })
})
