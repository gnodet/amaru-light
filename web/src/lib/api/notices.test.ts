import { environmentManager, QueryClient, QueryObserver } from '@tanstack/react-query'
import type { QueryKey } from '@tanstack/react-query'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { pollAll, refresher, type Notice } from './notices'
import { configKeys } from './config-queries'
import { eventsQuery, keys } from './queries'
import { wfKeys } from './workflow-queries'

const defaultIsServer = environmentManager.isServer()

let client: QueryClient
let refresh: ReturnType<typeof refresher>
let fetched: string[]
let stops: (() => void)[]

/** Show a query on the page; its loads go to `fetched` under `name`. */
function show(
  name: string,
  queryKey: QueryKey,
  load = () => Promise.resolve<unknown>({}),
  meta = {},
) {
  const queryFn = () => {
    fetched.push(name)
    return load()
  }
  const observer = new QueryObserver(client, { queryKey, queryFn, staleTime: Infinity, meta })
  stops.push(observer.subscribe(() => {}))
}

/** The queries that load again after `notices`. */
async function after(...notices: Notice[]) {
  // Longer than what is asked for least often waits.
  await vi.advanceTimersByTimeAsync(2_500)
  fetched = []
  for (const notice of notices) refresh.add(notice)
  await vi.advanceTimersByTimeAsync(1_000)
  return fetched.toSorted()
}

beforeEach(() => {
  environmentManager.setIsServer(() => false)
  vi.useFakeTimers()
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  refresh = refresher(client)
  fetched = []
  stops = []
})

afterEach(() => {
  refresh.stop()
  for (const stop of stops) stop()
  client.clear()
  vi.useRealTimers()
  vi.unstubAllGlobals()
  environmentManager.setIsServer(() => defaultIsServer)
})

/** What the page of ticket 4 with run 7 shows, and the lists beside it. */
function ticketPage() {
  show('ticket', keys.ticket(4))
  show('events', keys.events(4), () => Promise.resolve({ events: [{ id: 10 }], has_more: false }))
  show('pending', keys.pending(4))
  show('costs', keys.ticketCosts(4))
  show('runs', wfKeys.ticketRuns(4))
  show('run', wfKeys.run(7))
  show('counts', keys.ticketCounts(undefined))
  show('info', keys.info)
}

it('loads only what a notice is about', async () => {
  ticketPage()
  expect(await after({ kind: 'ticket', id: 4 })).toEqual(['counts', 'pending', 'ticket'])
  expect(await after({ kind: 'events', ticket: 4, last: 11 })).toEqual(['events'])
  expect(await after({ kind: 'run', id: 7, ticket: 4 })).toEqual(['run', 'runs', 'ticket'])
  expect(await after({ kind: 'step', run: 7, step: 3, ticket: 4 })).toEqual(['run', 'runs'])
  expect(await after({ kind: 'costs', ticket: 4 })).toEqual(['costs'])
  expect(await after({ kind: 'config', what: 'projects' })).toEqual([
    'counts',
    'events',
    'info',
    'pending',
    'ticket',
  ])
})

it('a working ticket leaves the page of another alone, but for the counts', async () => {
  ticketPage()
  const others: Notice[] = [
    { kind: 'ticket', id: 5 },
    { kind: 'events', ticket: 5, last: 12, run: 8, step: 9 },
    { kind: 'run', id: 8, ticket: 5 },
    { kind: 'step', run: 8, step: 9, ticket: 5 },
    { kind: 'costs', ticket: 5 },
    { kind: 'cron', id: 1 },
    { kind: 'worktrees' },
  ]
  expect(await after(...others)).toEqual(['counts'])
})

it('follows the lists, the open step, the jobs and the commands', async () => {
  show('page', keys.ticketPage('state=open'))
  show('activity', keys.projectEvents('me/app'))
  show('step', wfKeys.step(7, 3))
  show('other step', wfKeys.step(7, 4))
  show('active runs', [...wfKeys.activeRuns, 'me/app'])
  show('jobs', keys.cronJobs)
  show('logs', keys.cronLogs(1))
  show('worktrees', keys.worktreeList)
  show('overview', [...keys.costsOverviews, 'all', 'all'])
  show('login', keys.login('a1'))
  show('install', keys.install('codex'))
  show('workflow', wfKeys.workflow('w'))
  expect(await after({ kind: 'ticket', id: 9 })).toEqual(['page', 'worktrees'])
  const event: Notice = { kind: 'events', ticket: 9, last: 1, run: 7, step: 3 }
  expect(await after(event)).toEqual(['activity', 'step'])
  expect(await after({ kind: 'step', run: 1, step: 2, ticket: 9 })).toEqual(['active runs'])
  expect(await after({ kind: 'cron', id: 1 })).toEqual(['jobs', 'logs'])
  expect(await after({ kind: 'cron', id: 2 })).toEqual(['jobs'])
  expect(await after({ kind: 'cron' })).toEqual(['jobs', 'logs'])
  expect(await after({ kind: 'costs' })).toEqual(['overview'])
  expect(await after({ kind: 'sign_in', account: 'a1' })).toEqual(['login'])
  expect(await after({ kind: 'install', runtime: 'codex' })).toEqual(['install'])
  expect(await after({ kind: 'config', what: 'workflows' })).toEqual(['workflow'])
})

it('asks who is signed in again when an account changed, and only then', async () => {
  show('status', keys.accountStatus('work'))
  expect(await after({ kind: 'config', what: 'accounts' })).toEqual(['status'])
  expect(await after({ kind: 'config', what: 'secrets' })).toEqual([])
  expect(await after({ kind: 'sign_in', account: 'work' })).toEqual([])
})

it('does not ask for events the page has', async () => {
  ticketPage()
  expect(await after({ kind: 'events', ticket: 4, last: 10 })).toEqual([])
})

it('reads an event again that changed after it was loaded, and no older ones', async () => {
  const log = [1, 2, 3, 4].map((id) => ({ id, payload: {} as { output?: string } }))
  const asked: string[] = []
  vi.stubGlobal('fetch', async (path: string) => {
    asked.push(path)
    const { searchParams } = new URL(path, 'http://daemon')
    const after = Number(searchParams.get('after') ?? 1)
    return Response.json({ events: log.filter((e) => e.id > after), has_more: true })
  })
  const observer = new QueryObserver(client, { ...eventsQuery(client, 4), staleTime: Infinity })
  stops.push(observer.subscribe(() => {}))
  await vi.advanceTimersByTimeAsync(1_000)
  const shown = () => observer.getCurrentResult().data?.events.map((e) => [e.id, e.payload])
  expect(shown()).toEqual([
    [2, {}],
    [3, {}],
    [4, {}],
  ])
  log[2]!.payload = { output: 'ok' }
  log.push({ id: 5, payload: {} })
  asked.length = 0
  await after(
    { kind: 'events', ticket: 4, last: 5 },
    { kind: 'events', ticket: 4, last: 3, changed: true },
  )
  const now = [
    [2, {}],
    [3, { output: 'ok' }],
    [4, {}],
    [5, {}],
  ]
  expect(shown()).toEqual(now)
  expect(asked).toEqual(['/api/tickets/4/events?after=2'])
  // One the page does not show, and a repeated notice of a new one.
  await after(
    { kind: 'events', ticket: 4, last: 1, changed: true },
    { kind: 'events', ticket: 4, last: 4 },
  )
  expect(asked).toHaveLength(1)
  // A change alone, with nothing new.
  log[2]!.payload = { output: 'more' }
  await after({ kind: 'events', ticket: 4, last: 3, changed: true })
  expect(shown()?.[1]).toEqual([3, { output: 'more' }])
  // The change is read once; then only newer events are.
  await after({ kind: 'events', ticket: 4, last: 6 })
  expect(asked.at(-1)).toBe('/api/tickets/4/events?after=5')
  // Changes may have been missed.
  log[3]!.payload = { output: 'late' }
  await after({ kind: 'resync' })
  expect(shown()?.[2]).toEqual([4, { output: 'late' }])
})

it('an event that changes while the log loads is read again after', async () => {
  const output = { output: 'ok' }
  const answers: ((response: Response) => void)[] = []
  const asked: string[] = []
  vi.stubGlobal('fetch', (path: string) => {
    asked.push(path)
    return new Promise((resolve) => answers.push(resolve))
  })
  const page = (payload: unknown) =>
    Response.json({ events: [{ id: 1, payload }], has_more: false })
  const observer = new QueryObserver(client, { ...eventsQuery(client, 4), staleTime: Infinity })
  stops.push(observer.subscribe(() => {}))
  refresh.add({ kind: 'events', ticket: 4, last: 1, changed: true })
  await vi.advanceTimersByTimeAsync(1_000)
  answers[0]?.(page({}))
  await vi.advanceTimersByTimeAsync(1_000)
  answers[1]?.(page(output))
  await vi.advanceTimersByTimeAsync(1_000)
  expect(observer.getCurrentResult().data?.events).toEqual([{ id: 1, payload: output }])
  expect(asked).toEqual(['/api/tickets/4/events?limit=200', '/api/tickets/4/events?after=0'])
})

it('a working agent reloads the activity and the open step at most every 2 s', async () => {
  show('activity', keys.projectEvents('me/app'))
  show('step', wfKeys.step(7, 3))
  await vi.advanceTimersByTimeAsync(2_000)
  fetched = []
  const event = (last: number): Notice => ({ kind: 'events', ticket: 4, last, run: 7, step: 3 })
  refresh.add(event(1))
  await vi.advanceTimersByTimeAsync(200)
  expect(fetched.toSorted()).toEqual(['activity', 'step'])
  for (let i = 0; i < 100; i += 1) {
    refresh.add(event(i + 2))
    await vi.advanceTimersByTimeAsync(100)
  }
  const loads = fetched.filter((name) => name === 'step').length
  expect(loads).toBeGreaterThanOrEqual(4)
  expect(loads).toBeLessThanOrEqual(6)
  // The last event is not left out.
  fetched = []
  refresh.add(event(200))
  await vi.advanceTimersByTimeAsync(3_000)
  expect(fetched.toSorted()).toEqual(['activity', 'step'])
})

it('a resync loads all that is shown once, but not what runs tools', async () => {
  ticketPage()
  show('checks', configKeys.checks, undefined, { onDemand: true })
  const all = ['costs', 'counts', 'events', 'info', 'pending', 'run', 'runs', 'ticket']
  expect(await after({ kind: 'resync' }, { kind: 'ticket', id: 4 })).toEqual(all)
  show('runtimes', keys.runtimes)
  show('status', keys.accountStatus('work'))
  await vi.advanceTimersByTimeAsync(0)
  fetched = []
  pollAll(client)
  await vi.advanceTimersByTimeAsync(0)
  expect(fetched.toSorted()).toEqual(all)
})

it('a stream of notices loads a query at most every 500 ms, and once at the end', async () => {
  show('ticket', keys.ticket(4))
  await vi.advanceTimersByTimeAsync(1_000)
  fetched = []
  for (let i = 0; i < 60; i += 1) {
    refresh.add({ kind: 'ticket', id: 4 })
    await vi.advanceTimersByTimeAsync(50)
  }
  expect(fetched.length).toBeGreaterThanOrEqual(4)
  expect(fetched.length).toBeLessThanOrEqual(7)
  const before = fetched.length
  refresh.add({ kind: 'ticket', id: 4 })
  await vi.advanceTimersByTimeAsync(1_000)
  expect(fetched.length).toBe(before + 1)
  await vi.advanceTimersByTimeAsync(60_000)
  expect(fetched.length).toBe(before + 1)
})

it('a query that was loading when the change came loads again after', async () => {
  let answer: ((value: unknown) => void) | undefined
  show('ticket', keys.ticket(4), () => new Promise((resolve) => (answer = resolve)))
  refresh.add({ kind: 'ticket', id: 4 })
  await vi.advanceTimersByTimeAsync(3_000)
  expect(fetched).toEqual(['ticket'])
  answer?.({ state: 'before the change' })
  await vi.advanceTimersByTimeAsync(1_000)
  expect(fetched).toEqual(['ticket', 'ticket'])
})

it('a notifications notice loads every notification list, and nothing else', async () => {
  ticketPage()
  show('all', keys.notificationList('all'))
  show('errors', keys.notificationList('errors'))
  expect(await after({ kind: 'notifications' })).toEqual(['all', 'errors'])
  expect(await after({ kind: 'ticket', id: 5 })).toEqual(['counts'])
})
