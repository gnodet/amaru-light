// What each change notice of the daemon (`Notice` in src/changes.rs) means
// for the page: which of its queries to ask again.

import type { Query, QueryClient, QueryKey } from '@tanstack/react-query'
import { configKeys } from './config-queries'
import { liveStatus } from './live'
import { keys, rereadEvents, rereadRecentEvents } from './queries'
import type { TicketEvents } from './types'
import { wfKeys } from './workflow-queries'

export type Notice =
  | { kind: 'ticket'; id: number }
  | {
      kind: 'events'
      ticket: number
      last: number
      /** `last` is an older event that changed, not a new one. */
      changed?: boolean
      run?: number
      step?: number
    }
  | { kind: 'run'; id: number; ticket: number }
  | { kind: 'step'; run: number; step: number; ticket: number }
  | { kind: 'costs'; ticket?: number }
  | { kind: 'cron'; id?: number }
  | { kind: 'config'; what: string }
  | { kind: 'sign_in'; account: string }
  | { kind: 'install'; runtime: string }
  | { kind: 'worktrees' }
  | { kind: 'notifications' }
  | { kind: 'resync' }

/** The queries of a key, and of the longer keys it starts unless `exact`. */
export interface Stale {
  queryKey: QueryKey
  exact?: boolean
  /** The least time between an answer and the next request, in ms. */
  apart?: number
}

const only = (queryKey: QueryKey): Stale => ({ queryKey, exact: true })
const under = (queryKey: QueryKey): Stale => ({ queryKey })

/** An event reloads every opened page of a project's activity, and all events
 *  of the open step: too much for each time an agent writes something. */
const SELDOM_MS = 2_000
const seldom = (stale: Stale): Stale => ({ ...stale, apart: SELDOM_MS })

const runLists = (ticket: number) => [
  under(wfKeys.activeRuns),
  under(wfKeys.workflowRuns),
  only(wfKeys.ticketRuns(ticket)),
]

/** Everything set on the page; what the page shows of a ticket names its
 *  agent and links, which come from the settings. */
const SETTINGS: Stale[] = [
  keys.info,
  keys.runtimes,
  keys.accounts,
  keys.roles,
  keys.resources,
  keys.profiles,
  keys.mcpServers,
  keys.mcpCatalog,
  configKeys.policy,
  configKeys.secrets,
  keys.tickets,
]
  .map(under)
  // Not the checks under it, which run tools.
  .concat(only(configKeys.setup))

/** What to ask again after a notice; a `resync` is about every query. */
export function staleAfter(notice: Notice): Stale[] {
  switch (notice.kind) {
    case 'ticket':
      return [
        only(keys.ticket(notice.id)),
        only(keys.pending(notice.id)),
        under(keys.ticketPages),
        under(keys.ticketCountsAll),
        // Whether a worktree is still needed depends on its ticket.
        only(keys.worktreeList),
      ]
    case 'events':
      return [
        only(keys.events(notice.ticket)),
        seldom(under(keys.projects)),
        ...(notice.run !== undefined && notice.step !== undefined
          ? [seldom(only(wfKeys.step(notice.run, notice.step)))]
          : []),
      ]
    case 'run':
      return [
        under(wfKeys.run(notice.id)),
        ...runLists(notice.ticket),
        // Whether the ticket waits for an answer on the page.
        only(keys.ticket(notice.ticket)),
      ]
    case 'step':
      return [under(wfKeys.run(notice.run)), ...runLists(notice.ticket)]
    case 'costs':
      return [
        under(keys.costsOverviews),
        ...(notice.ticket === undefined ? [] : [only(keys.ticketCosts(notice.ticket))]),
      ]
    case 'cron':
      return [
        under(keys.cronJobs),
        under(notice.id === undefined ? keys.cronLogsAll : keys.cronLogs(notice.id)),
      ]
    case 'config':
      if (notice.what === 'workflows') return [under(wfKeys.all)]
      // Also told when someone signed in or out.
      return notice.what === 'accounts' ? [...SETTINGS, under(keys.accountStatuses)] : SETTINGS
    case 'sign_in':
      return [only(keys.login(notice.account))]
    case 'install':
      return [only(keys.install(notice.runtime))]
    case 'worktrees':
      return [only(keys.worktreeList)]
    case 'notifications':
      // Also told when one is read, so other tabs follow.
      return [under(keys.notifications)]
    case 'resync':
      return [under([])]
    default:
      // A newer daemon's: the page is loaded again after an upgrade.
      return []
  }
}

/** Queries that only run when asked: they run tools or walk the disk. */
const onDemand = (query: Query) => query.meta?.onDemand === true

/** Asking for these can run an agent CLI: the runtimes, each time, for their
 *  versions, and an account, while the daemon has no answer about it. */
const RUNS_CLIS: unknown[] = [keys.runtimes[0], keys.accountStatuses[0]]

/** Ask again for all the page shows, while no notices come, but not for what
 *  runs the agent CLIs. */
export function pollAll(client: QueryClient) {
  rereadRecentEvents(client)
  void client.invalidateQueries({
    predicate: (query) => !onDemand(query) && !RUNS_CLIS.includes(query.queryKey[0]),
  })
}

/** Act on the stream coming back and breaking, until the returned function is
 *  called. */
export function followStatus(client: QueryClient) {
  return liveStatus.subscribe(() => {
    if (liveStatus.get() === 'live') {
      // Polling ends, and no notice tells that what failed would work now.
      void client.invalidateQueries({
        predicate: (query) => !onDemand(query) && query.state.status === 'error',
      })
    } else {
      // Each answer sets when to ask again (`outputPoll`): without one, a
      // command that runs already would go on waiting for notices.
      void client.invalidateQueries(under(keys.installs))
      void client.invalidateQueries(under(keys.logins))
    }
  })
}

/** Notices often come together: a saved ticket, its event and its run. */
const TOGETHER_MS = 100
/** A working agent writes several events a second: ask at most this often, or
 *  less often for what is `seldom`. */
const APART_MS = 500

/**
 * Collects notices and marks the queries they are about as stale, so that
 * the ones on screen load again and the others do when they are next shown.
 * A query that is loading is left until it is done: its answer may be older
 * than the change, and stopping it each time would keep a slow one from ever
 * getting an answer.
 */
export function refresher(client: QueryClient) {
  const stale = new Map<string, Stale>()
  let timer: ReturnType<typeof setTimeout> | undefined
  let flushed = 0

  const later = () => {
    timer ??= setTimeout(flush, Math.max(TOGETHER_MS, flushed + APART_MS - Date.now()))
  }

  function flush() {
    timer = undefined
    flushed = Date.now()
    const all = [...stale.values()]
    stale.clear()
    const ready = new Map<string, Query>()
    for (const { apart = 0, ...filter } of all) {
      for (const query of client.getQueryCache().findAll(filter)) {
        if (onDemand(query)) continue
        const early = Date.now() < query.state.dataUpdatedAt + apart
        if (early || query.state.fetchStatus === 'fetching') {
          const left = { ...only(query.queryKey), apart }
          stale.set(JSON.stringify(left), left)
        } else {
          ready.set(query.queryHash, query)
        }
      }
    }
    for (const query of ready.values()) void client.invalidateQueries(only(query.queryKey))
    if (stale.size) later()
  }

  return {
    add(notice: Notice) {
      if (notice.kind === 'resync') rereadRecentEvents(client)
      if (notice.kind === 'events' && notice.changed) {
        rereadEvents(client, notice.ticket, notice.last)
      }
      for (const filter of staleAfter(notice)) {
        if (isLoaded(client, notice, filter)) continue
        stale.set(JSON.stringify(filter), filter)
      }
      later()
    },
    stop() {
      clearTimeout(timer)
      timer = undefined
      stale.clear()
    },
  }
}

/** Whether `filter` is the event log a notice is about, and the page needs
 *  nothing more: it has the new event, or does not show the changed one. */
function isLoaded(client: QueryClient, notice: Notice, filter: Stale): boolean {
  if (notice.kind !== 'events' || filter.queryKey[2] !== keys.events(notice.ticket)[2]) return false
  const events = client.getQueryData<TicketEvents>(filter.queryKey)?.events
  const [oldest, newest] = [events?.[0], events?.at(-1)]
  if (!oldest || !newest) return false
  return notice.changed ? notice.last < oldest.id : notice.last <= newest.id
}
