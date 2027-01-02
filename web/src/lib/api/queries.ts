// Every API call the page makes, as TanStack Query options and mutations.

import {
  infiniteQueryOptions,
  keepPreviousData,
  queryOptions,
  mutationOptions,
  useMutation,
  useMutationState,
  useQueries,
  useQuery,
  useQueryClient,
  type QueryClient,
} from '@tanstack/react-query'
import { api, ApiError } from './client'
import { liveStatus } from './live'
import { limiter } from '@/lib/limit'
import type { Read } from '@/lib/notifications'
import type {
  Account,
  Claimed,
  BuildFreed,
  Cleaned,
  CronJob,
  CronJobSpec,
  CronLog,
  Deleted,
  EffortLevel,
  FollowUps,
  HostView,
  Info,
  InstallResult,
  McpCatalogEntry,
  McpServer,
  McpServerSpec,
  McpTest,
  LoginStatus,
  LoginView,
  NotificationFilter,
  NotificationPage,
  Pending,
  Plan,
  Profile,
  ProfileSpec,
  ProjectEvents,
  ResolvedRef,
  Resource,
  ResourceKind,
  ResourceSpec,
  ResourceVersion,
  Role,
  RoleSpec,
  Runtimes,
  Ticket,
  UsageLimit,
  TicketCounts,
  TicketPage,
  TicketEvents,
  Worktree,
  Worktrees,
  WorktreeSize,
} from './types'

/** How often to ask for the output of a command that runs while no notices
 *  come (`live.ts`): a person waits for the link or the code in it. */
const OUTPUT_POLL_MS = 1_500

/** Runs only when asked, never because something changed: it runs a tool or
 *  walks the disk. */
export const ON_DEMAND = { onDemand: true }

/** The goal the tickets counted have, or the one they do not have. */
export interface GoalFilter {
  goal?: string
  not_goal?: string
}

export const keys = {
  info: ['info'] as const,
  tickets: ['tickets'] as const,
  ticketPages: ['tickets', 'page'] as const,
  ticketPage: (params: string) => ['tickets', 'page', params] as const,
  ticketCountsAll: ['tickets', 'counts'] as const,
  ticketCounts: (repo: string | undefined, kind?: string, goals: GoalFilter = {}) =>
    ['tickets', 'counts', repo ?? '', kind ?? '', goals.goal ?? '', goals.not_goal ?? ''] as const,
  projects: ['projects'] as const,
  projectEvents: (repo: string) => ['projects', repo, 'events'] as const,
  ticket: (id: number) => ['tickets', id] as const,
  awaited: (id: number, since: string | null) => ['awaited', id, since] as const,
  events: (id: number) => ['tickets', id, 'events'] as const,
  pending: (id: number) => ['tickets', id, 'pending'] as const,
  plan: (id: number) => ['tickets', id, 'plan'] as const,
  followUps: (id: number) => ['tickets', id, 'follow-ups'] as const,
  runtimes: ['runtimes'] as const,
  installs: ['install'] as const,
  hosts: ['hosts'] as const,
  install: (name: string) => ['install', name] as const,
  accounts: ['accounts'] as const,
  accountStatuses: ['account-status'] as const,
  accountStatus: (id: string) => ['account-status', id] as const,
  logins: ['login'] as const,
  login: (id: string) => ['login', id] as const,
  roles: ['roles'] as const,
  role: (id: string) => ['roles', id] as const,
  resources: ['resources'] as const,
  resourceList: (kind: string) => ['resources', 'list', kind] as const,
  resource: (id: string) => ['resources', id] as const,
  versions: (id: string) => ['resources', id, 'versions'] as const,
  profiles: ['profiles'] as const,
  mcpServers: ['mcp-servers'] as const,
  mcpServer: (id: string) => ['mcp-servers', id] as const,
  mcpCatalog: ['mcp-catalog'] as const,
  wanaku: ['wanaku'] as const,
  worktrees: ['worktrees'] as const,
  worktreeList: ['worktrees', 'list'] as const,
  worktreeSize: (host: string | null, path: string) =>
    ['worktrees', 'size', host ?? '', path] as const,
  cronJobs: ['cron-jobs'] as const,
  cronLogsAll: ['cron-logs'] as const,
  cronLogs: (id: number) => ['cron-logs', id] as const,
  notifications: ['notifications'] as const,
  newestNotifications: ['notifications', 'newest'] as const,
  notificationList: (filter: NotificationFilter) => ['notifications', 'list', filter] as const,
  readNotifications: ['notifications', 'read'] as const,
  costsOverviews: ['costs', 'overview'] as const,
  insights: ['insights'] as const,
  ticketCosts: (id: number) => ['costs', 'ticket', id] as const,
}

const runtimePath = (name: string) => `/api/runtimes/${encodeURIComponent(name)}`
const accountPath = (id: string) => `/api/accounts/${encodeURIComponent(id)}`
const enc = encodeURIComponent

export const infoQuery = queryOptions({
  queryKey: keys.info,
  queryFn: () => api.get<Info>('/api/info'),
})

/** The daemon sends no notice when a host comes or goes, so the hosts poll. */
const HOSTS_POLL_MS = 10_000

/** The remote hosts that said hello since the daemon started; `[]` with hosts disabled. */
export const hostsQuery = queryOptions({
  queryKey: keys.hosts,
  queryFn: () => api.get<HostView[]>('/api/hosts'),
  refetchInterval: HOSTS_POLL_MS,
})

/** One page of tickets; `params` from `ticketParams`. The old page stays up while the next loads. */
export const ticketPageQuery = (params: string) =>
  queryOptions({
    queryKey: keys.ticketPage(params),
    queryFn: () => api.get<TicketPage>(`/api/tickets?${params}`),
    placeholderData: keepPreviousData,
  })

/**
 * Every ticket by state, and the unfinished ones by agent; of one project or of
 * all. With a `kind`, only the tickets of that kind count as waiting; with a
 * `goal`, only the tickets of that goal count, and with `not_goal` those of that
 * goal do not.
 */
export const ticketCountsQuery = (repo?: string, kind?: string, goals: GoalFilter = {}) =>
  queryOptions({
    queryKey: keys.ticketCounts(repo, kind, goals),
    queryFn: () => {
      const params = new URLSearchParams()
      if (repo) params.set('repo', repo)
      if (kind) params.set('kind', kind)
      if (goals.goal) params.set('goal', goals.goal)
      if (goals.not_goal) params.set('not_goal', goals.not_goal)
      const query = params.toString()
      return api.get<TicketCounts>(`/api/tickets/counts${query ? `?${query}` : ''}`)
    },
  })

/** Off while notices tell of new output. */
const outputPoll = () => (liveStatus.get() === 'live' ? false : OUTPUT_POLL_MS)

const EVENTS_PER_PAGE = 30

/** A project's activity, newest first; each next page is older. */
export const projectEventsQuery = (repo: string) =>
  infiniteQueryOptions({
    queryKey: keys.projectEvents(repo),
    queryFn: ({ pageParam }) => {
      const params = new URLSearchParams({ repo, limit: String(EVENTS_PER_PAGE) })
      if (pageParam !== null) params.set('before', String(pageParam))
      return api.get<ProjectEvents>(`/api/projects/events?${params}`)
    },
    initialPageParam: null as number | null,
    getNextPageParam: (last) => last.next_before,
  })

export const ticketQuery = (id: number) =>
  queryOptions({
    queryKey: keys.ticket(id),
    queryFn: () => api.get<Ticket>(`/api/tickets/${id}`),
  })

export const pendingQuery = (id: number) =>
  queryOptions({
    queryKey: keys.pending(id),
    queryFn: () => api.get<Pending>(`/api/tickets/${id}/pending`),
  })

/** The plan the plan phase wrote, while the worktree still holds it. */
export const planQuery = (id: number) =>
  queryOptions({
    queryKey: keys.plan(id),
    queryFn: () => api.get<Plan>(`/api/tickets/${id}/plan`),
  })

export const followUpsQuery = (id: number) =>
  queryOptions({
    queryKey: keys.followUps(id),
    queryFn: () => api.get<FollowUps>(`/api/tickets/${id}/follow-ups`),
  })

const TICKET_EVENTS_PER_PAGE = 200
/** The most events the daemon sends at once (`MAX_EVENTS` in src/web/api.rs). */
const MAX_EVENTS = 1_000

/** By ticket, the first event of its log to read again. A new object for each
 *  change, so that a load knows whether one came while it ran. */
const changedLogs = new WeakMap<QueryClient, Map<number, { from: number }>>()

const changedIn = (client: QueryClient) => {
  const logs = changedLogs.get(client) ?? new Map<number, { from: number }>()
  changedLogs.set(client, logs)
  return logs
}

/** Have the next load of a ticket's log read the events from `from` on again:
 *  they changed after the page may have loaded them. Those older than what
 *  the page has come with an older page, if at all. */
export function rereadEvents(client: QueryClient, id: number, from: number) {
  const log = client.getQueryState<TicketEvents>(keys.events(id))
  if (!log || from < (log.data?.events[0]?.id ?? 0)) return
  const logs = changedIn(client)
  logs.set(id, { from: Math.min(from, logs.get(id)?.from ?? from) })
}

/** Have each log read its last page again, when changes may have been missed. */
export function rereadRecentEvents(client: QueryClient) {
  for (const query of client.getQueryCache().findAll({ queryKey: keys.tickets })) {
    const [, id, part] = query.queryKey
    if (typeof id !== 'number' || part !== 'events') continue
    const events = (query.state.data as TicketEvents | undefined)?.events
    const first = events?.at(-TICKET_EVENTS_PER_PAGE) ?? events?.[0]
    if (first) rereadEvents(client, id, first.id)
  }
}

/** Every event of a ticket after the event `last`. */
async function eventsAfter(id: number, last: number) {
  const events: TicketEvents['events'] = []
  for (;;) {
    const after = events.at(-1)?.id ?? last
    // oxlint-disable-next-line no-await-in-loop -- each page starts where the last one ended
    const page = await api.get<TicketEvents>(`/api/tickets/${id}/events?after=${after}`)
    events.push(...page.events)
    if (page.events.length < MAX_EVENTS) return events
  }
}

/**
 * The ticket's event log, loaded newest-first with pagination.
 * Initial load fetches the last {@link TICKET_EVENTS_PER_PAGE} events;
 * each later one adds the new events via `after`, and replaces those that
 * {@link rereadEvents} named.
 * Use {@link loadOlderEvents} to prepend older pages on scroll.
 */
export const eventsQuery = (client: QueryClient, id: number) =>
  queryOptions({
    queryKey: keys.events(id),
    queryFn: async (): Promise<TicketEvents> => {
      const prev = client.getQueryData<TicketEvents>(keys.events(id))
      const logs = changedIn(client)
      const changed = logs.get(id)
      // One that came while this load ran is left for the next.
      const done = () => {
        if (logs.get(id) === changed) logs.delete(id)
      }
      if (!prev) {
        const page = await api.get<TicketEvents>(
          `/api/tickets/${id}/events?limit=${TICKET_EVENTS_PER_PAGE}`,
        )
        done()
        return page
      }
      const oldest = prev.events[0]?.id ?? 0
      const newest = prev.events.at(-1)?.id ?? 0
      const from = Math.max(changed?.from ?? Infinity, oldest)
      const read = await eventsAfter(id, Math.min(from - 1, newest))
      done()
      const latest = client.getQueryData<TicketEvents>(keys.events(id)) ?? prev
      const first = read[0]
      if (!first) return latest
      return { ...latest, events: [...latest.events.filter((e) => e.id < first.id), ...read] }
    },
  })

export async function loadOlderEvents(client: QueryClient, id: number): Promise<void> {
  const data = client.getQueryData<TicketEvents>(keys.events(id))
  const oldest = data?.events[0]
  if (!data?.has_more || !oldest) return
  // A load of newer events goes on: it adds them to what is there when it ends.
  const page = await api.get<TicketEvents>(
    `/api/tickets/${id}/events?before=${oldest.id}&limit=${TICKET_EVENTS_PER_PAGE}`,
  )
  client.setQueryData<TicketEvents>(keys.events(id), (prev) => {
    if (!prev) return prev
    return { events: [...page.events, ...prev.events], has_more: page.has_more }
  })
}

export const runtimesQuery = queryOptions({
  queryKey: keys.runtimes,
  queryFn: () => api.get<Runtimes>('/api/runtimes'),
})

/** A command's output, or null when none has run since the daemon started. */
async function orNone<T>(load: Promise<T>): Promise<T | null> {
  try {
    return await load
  } catch (err) {
    if (err instanceof ApiError && err.status === 404) return null
    throw err
  }
}

export const installQuery = (name: string, initial: InstallResult | null) =>
  queryOptions({
    queryKey: keys.install(name),
    queryFn: () => orNone(api.get<InstallResult>(`${runtimePath(name)}/install`)),
    initialData: initial,
    // The list carries the session; mutations and notices keep it fresh.
    staleTime: Infinity,
    refetchInterval: (query) => (query.state.data?.view.running ? outputPoll() : false),
  })

export const accountsQuery = queryOptions({
  queryKey: keys.accounts,
  queryFn: () => api.get<Account[]>('/api/accounts'),
})

export const accountStatusQuery = (id: string, enabled: boolean) =>
  queryOptions({
    queryKey: keys.accountStatus(id),
    queryFn: () => api.get<LoginStatus>(`${accountPath(id)}/status`),
    enabled,
    // The daemon keeps its answers: asking again is cheap, and a notice about
    // the accounts does so (`notices.ts`).
  })

/** The status of every account by id, as far as it is known. The daemon keeps
 *  its answers, so this runs no command for an account it already asked. */
export function useAccountStatuses(): Record<string, LoginStatus> {
  const accounts = (useQuery(accountsQuery).data ?? []).filter((a) => !a.error)
  const results = useQueries({ queries: accounts.map((a) => accountStatusQuery(a.id, true)) })
  return Object.fromEntries(
    accounts.flatMap((a, i) => {
      const status = results[i]?.data
      return status ? [[a.id, status]] : []
    }),
  )
}

export const loginQuery = (id: string, initial: LoginView | null) =>
  queryOptions({
    queryKey: keys.login(id),
    queryFn: () => orNone(api.get<LoginView>(`${accountPath(id)}/login`)),
    initialData: initial,
    // The list carries the session; mutations and notices keep it fresh.
    staleTime: Infinity,
    refetchInterval: (query) => (query.state.data?.running ? outputPoll() : false),
  })

export const rolesQuery = queryOptions({
  queryKey: keys.roles,
  queryFn: () => api.get<Role[]>('/api/roles'),
})

export const roleQuery = (id: string) =>
  queryOptions({
    queryKey: keys.role(id),
    queryFn: () => api.get<Role>(`/api/roles/${enc(id)}`),
  })

export const resourcesQuery = (kind?: ResourceKind) =>
  queryOptions({
    queryKey: keys.resourceList(kind ?? ''),
    queryFn: () => api.get<Resource[]>(kind ? `/api/resources?kind=${kind}` : '/api/resources'),
  })

export const resourceQuery = (id: string) =>
  queryOptions({
    queryKey: keys.resource(id),
    queryFn: () => api.get<Resource>(`/api/resources/${enc(id)}`),
  })

export const versionsQuery = (id: string) =>
  queryOptions({
    queryKey: keys.versions(id),
    queryFn: () => api.get<ResourceVersion[]>(`/api/resources/${enc(id)}/versions`),
  })

export const profilesQuery = queryOptions({
  queryKey: keys.profiles,
  queryFn: () => api.get<Profile[]>('/api/profiles'),
})

export const mcpServersQuery = queryOptions({
  queryKey: keys.mcpServers,
  queryFn: () => api.get<McpServer[]>('/api/mcp-servers'),
})

export const mcpServerQuery = (id: string) =>
  queryOptions({
    queryKey: keys.mcpServer(id),
    queryFn: () => api.get<McpServer>(`/api/mcp-servers/${enc(id)}`),
  })

export const mcpCatalogQuery = queryOptions({
  queryKey: keys.mcpCatalog,
  queryFn: () => api.get<McpCatalogEntry[]>('/api/mcp-catalog'),
})

/**
 * The worktrees on disk, without their sizes: quick, so it follows the
 * daemon's notices like the other lists. The daemon deletes left-over
 * worktrees and frees space by itself; a page left open has to show that,
 * not the state it was opened on. `amaru clean` on the command line sends no
 * notice, so it also loads again when the page comes back into view. The
 * sizes below do not follow: measuring walks every file.
 */
export const worktreesQuery = queryOptions({
  queryKey: keys.worktreeList,
  queryFn: () => api.get<Worktrees>('/api/worktrees'),
  refetchOnWindowFocus: 'always',
})

/**
 * Size requests in flight at once. The daemon answers over HTTP/1, where a
 * browser opens about 6 connections per host: a few walks must not hold
 * them all and keep the other requests waiting. 4 matches the walks the
 * daemon runs at once (`cleanup::MEASURING`).
 */
const measuring = limiter(4)

/**
 * The size of one worktree, measured on the machine it is on. Measuring walks
 * every file: only on demand. The request is cancelled when no page shows the
 * size any more.
 */
export const worktreeSizeQuery = (w: Pick<Worktree, 'host' | 'path'>) =>
  queryOptions({
    queryKey: keys.worktreeSize(w.host, w.path),
    queryFn: ({ signal }) =>
      measuring(() => {
        const on = w.host === null ? '' : `&host=${enc(w.host)}`
        return api.get<WorktreeSize>(`/api/worktrees/size?path=${enc(w.path)}${on}`, signal)
      }, signal),
    staleTime: Infinity,
    retry: false,
    meta: ON_DEMAND,
  })

export function resolveRef(reference: string) {
  return api.get<ResolvedRef>(`/api/resolve?ref=${encodeURIComponent(reference)}`)
}

/** What a ticket that waits for babysit or takeover asks about. It costs GitHub
 *  calls, so it is asked once a minute at most, and again when the ticket blocks
 *  anew. */
export const awaitedQuery = (t: Pick<Ticket, 'id' | 'reference' | 'blocked_at'>) =>
  queryOptions({
    queryKey: keys.awaited(t.id, t.blocked_at),
    queryFn: () => resolveRef(t.reference),
    staleTime: 60_000,
  })

// ---------- mutations ----------

export function useClaim() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: {
      issue: string
      analyze: boolean
      review: boolean
      agent: string
      adopt_mode?: 'babysit' | 'takeover'
    }) => api.post<Claimed>('/api/tickets', body),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.tickets }),
  })
}

export type TicketAction =
  'unblock' | 'publish' | 'skip-checks' | 'promote' | 'retry' | 'cancel' | 'resolve'

/** Start a discussion: a conversation with the agent, no forge issue. */
export function useStartDiscussion() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { repo: string; title: string; topic: string; agent?: string }) =>
      api.post<Claimed>('/api/discussions', body),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.tickets }),
  })
}

/** Refresh everything a change to one ticket shows up in. */
function refreshTicket(client: QueryClient, ticket: Ticket) {
  client.setQueryData(keys.ticket(ticket.id), ticket)
  void client.invalidateQueries({ queryKey: keys.ticket(ticket.id) })
  void client.invalidateQueries({ queryKey: keys.ticketPages })
  void client.invalidateQueries({ queryKey: keys.ticketCountsAll })
  void client.invalidateQueries({ queryKey: keys.projects })
}

export function useTicketAction(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (action: TicketAction) => api.post<Ticket>(`/api/tickets/${id}/${action}`),
    onSuccess: (ticket) => refreshTicket(client, ticket),
  })
}

/** Set a ticket's effort level and whether it plans, before implementation starts. */
export function useSetEffort(id: number) {
  const client = useQueryClient()
  return useMutation({
    // plan: true/false sets it, null clears it back to automatic, omitted keeps it.
    mutationFn: (body: { level?: EffortLevel; plan?: boolean | null }) =>
      api.post<Ticket>(`/api/tickets/${id}/effort`, body),
    onSuccess: (ticket) => refreshTicket(client, ticket),
  })
}

/** `POST /api/tickets/{id}/fork-first`: work on the fork first, or upstream. */
export function useForkFirst(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (forkFirst: boolean) =>
      api.post<Ticket>(`/api/tickets/${id}/fork-first`, { fork_first: forkFirst }),
    onSuccess: (ticket) => refreshTicket(client, ticket),
  })
}

export function useGuide(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (text: string) => api.post<Ticket>(`/api/tickets/${id}/guide`, { text }),
    onSuccess: (ticket) => refreshTicket(client, ticket),
  })
}

export type FollowUpAction = 'issue' | 'fix' | 'dismiss'

/** Decide what becomes of a note in an approval; an issue needs a `title`. */
export function useFollowUp(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({
      note,
      action,
      title,
    }: {
      note: number
      action: FollowUpAction
      title?: string
    }) =>
      api.post<FollowUps>(
        `/api/tickets/${id}/follow-ups/${note}/${action}`,
        action === 'issue' ? { title } : undefined,
      ),
    onSuccess: (all) => {
      client.setQueryData(keys.followUps(id), all)
      void client.invalidateQueries({ queryKey: keys.ticket(id) })
    },
    // Somebody else may have decided first: show what they chose.
    onError: () => client.invalidateQueries({ queryKey: keys.followUps(id) }),
  })
}

export function useChooseAgent(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (agent: string) => api.post<Ticket>(`/api/tickets/${id}/agent`, { agent }),
    onSuccess: (ticket) => refreshTicket(client, ticket),
  })
}

/** Forget an account's usage limit: its tickets are tried again now. */
export function useClearLimit() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (account: string) => api.post<UsageLimit[]>('/api/usage-limits/clear', { account }),
    onSuccess: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.info }),
        client.invalidateQueries({ queryKey: keys.tickets }),
      ]),
  })
}

/** Start, feed or stop an account's sign-in. `account` in the call wins over
 *  `id`, for an account made in the same event handler, before the render
 *  that would give the hook its id. */
export function useLogin(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: async ({
      account = id,
      path,
      body,
    }: {
      account?: string
      path: '' | '/input' | '/cancel'
      body?: unknown
    }) => ({
      account,
      view: await api.post<LoginView>(`${accountPath(account)}/login${path}`, body),
    }),
    onSuccess: ({ account, view }) => client.setQueryData(keys.login(account), view),
  })
}

/** Show `status` of account `id`, and reload the others: two runtimes can
 *  share one sign-in. */
function refreshStatuses(client: QueryClient, id: string, status: LoginStatus) {
  client.setQueryData(keys.accountStatus(id), status)
  void client.invalidateQueries({
    queryKey: keys.accountStatuses,
    predicate: (query) => query.queryKey[1] !== id,
  })
}

/** Ask an account's CLI again, instead of taking the daemon's last answer. */
export function useCheckAccount(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.get<LoginStatus>(`${accountPath(id)}/status?refresh=true`),
    onSuccess: (status) => refreshStatuses(client, id, status),
  })
}

export function useLogout(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.post<LoginStatus>(`${accountPath(id)}/logout`),
    onSuccess: (status) => {
      refreshStatuses(client, id, status)
      void client.invalidateQueries({ queryKey: keys.info })
    },
  })
}

/** Refresh what lists accounts, roles, resources or profiles. */
function refreshAgents(client: QueryClient) {
  for (const key of [
    keys.accounts,
    keys.roles,
    keys.resources,
    keys.profiles,
    keys.runtimes,
    keys.mcpServers,
    keys.mcpCatalog,
    keys.wanaku,
  ]) {
    void client.invalidateQueries({ queryKey: key })
  }
  void client.invalidateQueries({ queryKey: keys.info })
}

export function useCreateAccount() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { name: string; driver: string; method: string; projects?: string[] }) =>
      api.post<Account>('/api/accounts', body),
    onSuccess: () => refreshAgents(client),
  })
}

export function useRenameAccount(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (name: string) => api.patch<Account>(accountPath(id), { name }),
    onSuccess: () => refreshAgents(client),
  })
}

/** Limit an account to projects; none opens it to any. */
export function useAccountProjects(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (projects: string[]) =>
      api.put<Account>(`${accountPath(id)}/projects`, { projects }),
    onSuccess: () => refreshAgents(client),
  })
}

export function useDeleteAccount(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(accountPath(id)),
    onSuccess: () => refreshAgents(client),
  })
}

export function useInstall(name: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (path: '' | '/cancel') =>
      api.post<InstallResult>(`${runtimePath(name)}/install${path}`),
    onSuccess: (result) => client.setQueryData(keys.install(name), result),
  })
}

export function useUninstall(name: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.post<InstallResult>(`${runtimePath(name)}/uninstall`),
    onSuccess: (result) => client.setQueryData(keys.install(name), result),
  })
}

export function useCreateRole() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: Partial<RoleSpec>) => api.post<Role>('/api/roles', spec),
    onSuccess: () => refreshAgents(client),
  })
}

/** Save a role's fields and the resources it makes available, all or nothing. */
export function useSaveRole(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ spec, resources }: { spec: RoleSpec; resources: string[] }) =>
      api.put<Role>(`/api/roles/${enc(id)}`, { spec, resources }),
    onSuccess: (role) => {
      client.setQueryData(keys.role(id), role)
      refreshAgents(client)
    },
  })
}

export function useDeleteRole(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(`/api/roles/${enc(id)}`),
    onSuccess: () => refreshAgents(client),
  })
}

export function useCreateResource() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: ResourceSpec) => api.post<Resource>('/api/resources', spec),
    onSuccess: () => refreshAgents(client),
  })
}

export function useSaveResource(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: ResourceSpec) => api.put<Resource>(`/api/resources/${enc(id)}`, spec),
    onSuccess: (resource) => {
      client.setQueryData(keys.resource(id), resource)
      refreshAgents(client)
    },
  })
}

export function useDeleteResource(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(`/api/resources/${enc(id)}`),
    onSuccess: () => refreshAgents(client),
  })
}

/** Create a profile, or save the one `id` names. */
export function useSaveProfile(id?: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: ProfileSpec) =>
      id
        ? api.put<Profile>(`/api/profiles/${enc(id)}`, spec)
        : api.post<Profile>('/api/profiles', spec),
    onSuccess: () => refreshAgents(client),
  })
}

export function useDeleteProfile(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(`/api/profiles/${enc(id)}`),
    onSuccess: () => refreshAgents(client),
  })
}

/** Add a server, made available to `roles`. */
export function useCreateMcpServer() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: McpServerSpec & { roles: string[] }) =>
      api.post<McpServer>('/api/mcp-servers', body),
    onSuccess: () => refreshAgents(client),
  })
}

export function useSaveMcpServer(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: McpServerSpec) => api.put<McpServer>(`/api/mcp-servers/${enc(id)}`, spec),
    onSuccess: (server) => {
      client.setQueryData(keys.mcpServer(id), server)
      refreshAgents(client)
    },
  })
}

export function useDeleteMcpServer(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(`/api/mcp-servers/${enc(id)}`),
    onSuccess: () => refreshAgents(client),
  })
}

/** Try a saved server (`id`), or the form's spec; a saved one keeps the result. */
export function useTestMcpServer(id?: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec?: McpServerSpec) =>
      id
        ? api.post<McpTest>(`/api/mcp-servers/${enc(id)}/test`)
        : api.post<McpTest>('/api/mcp-test', spec),
    onSuccess: () => {
      if (id) void client.invalidateQueries({ queryKey: keys.mcpServers })
    },
  })
}

/** Make a server available to exactly `roles`. */
export function useSetMcpServerRoles(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (roles: string[]) =>
      api.put<{ roles: string[] }>(`/api/mcp-servers/${enc(id)}/roles`, { roles }),
    onSuccess: () => refreshAgents(client),
  })
}

/** Make exactly `servers` available to a role. */
export function useSetRoleMcpServers(role: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (servers: string[]) =>
      api.put<Role>(`/api/roles/${enc(role)}/mcp-servers`, { servers }),
    onSuccess: (saved) => {
      client.setQueryData(keys.role(role), saved)
      refreshAgents(client)
    },
  })
}

/** Add a catalog entry with the secrets it needs and the roles that use it. */
export function useAddCatalogServer() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({
      key,
      secrets,
      roles,
    }: {
      key: string
      secrets: Record<string, string>
      roles: string[]
    }) => api.post<McpServer>(`/api/mcp-catalog/${enc(key)}`, { secrets, roles }),
    onSuccess: () => {
      refreshAgents(client)
      void client.invalidateQueries({ queryKey: ['secrets'] })
    },
  })
}

export function useClean() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (blocked: boolean) => api.post<Cleaned>('/api/worktrees/clean', { blocked }),
    onSettled: () => client.invalidateQueries({ queryKey: keys.worktrees }),
  })
}

/** Free the build output of the worktrees kept for review, blocked or waiting for a slot. */
export function useFreeBuild() {
  const client = useQueryClient()
  return useMutation({
    // Exactly the worktrees the page listed, each on its machine.
    mutationFn: (worktrees: readonly Pick<Worktree, 'host' | 'path'>[]) =>
      api.post<BuildFreed>('/api/worktrees/clean', {
        build: true,
        worktrees: worktrees.map(({ host, path }) => ({ host, path })),
      }),
    // The sizes are under `keys.worktrees` too: they are measured again.
    onSettled: () => client.invalidateQueries({ queryKey: keys.worktrees }),
  })
}

// --- Cost tracking ---

import type { CostsOverview, Insights, TicketCostView } from './types'

/** Costs over `period` (all time without it), for `project` (`owner/name`) or every project. */
export const costsOverviewQuery = (period?: string, project?: string) =>
  queryOptions({
    queryKey: [...keys.costsOverviews, period ?? 'all', project ?? 'all'] as const,
    queryFn: () => {
      const params = new URLSearchParams()
      if (period) params.set('period', period)
      if (project) params.set('project', project)
      const query = params.toString()
      return api.get<CostsOverview>(query ? `/api/costs?${query}` : '/api/costs')
    },
  })

/** What the bot did between two times, for `project` (`owner/name`) or every project. */
export const insightsQuery = (from: string, to: string, project?: string) =>
  queryOptions({
    queryKey: [...keys.insights, from, to, project ?? 'all'] as const,
    queryFn: () =>
      api.get<Insights>(
        `/api/insights?${new URLSearchParams({ from, to, ...(project ? { project } : {}) })}`,
      ),
  })

export const ticketCostsQuery = (id: number) =>
  queryOptions({
    queryKey: keys.ticketCosts(id),
    queryFn: () => api.get<TicketCostView>(`/api/costs/tickets/${id}`),
  })

// --- Cron jobs ---

export const cronJobsQuery = queryOptions({
  queryKey: keys.cronJobs,
  queryFn: () => api.get<CronJob[]>('/api/cron'),
})

export const cronJobQuery = (id: number) =>
  queryOptions({
    queryKey: [...keys.cronJobs, id] as const,
    queryFn: () => api.get<CronJob>(`/api/cron/${id}`),
  })

export const cronLogsQuery = (id: number) =>
  queryOptions({
    queryKey: keys.cronLogs(id),
    queryFn: () => api.get<CronLog[]>(`/api/cron/${id}/logs`),
  })

export function useCreateCronJob() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: CronJobSpec) => api.post<CronJob>('/api/cron', spec),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.cronJobs }),
  })
}

export function useUpdateCronJob(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: CronJobSpec) => api.put<CronJob>(`/api/cron/${id}`, spec),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.cronJobs }),
  })
}

export function useDeleteCronJob(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(`/api/cron/${id}`),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.cronJobs }),
  })
}

export function useTriggerCronJob(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.post<{ triggered: number }>(`/api/cron/${id}/run`),
    onSuccess: () => {
      client.invalidateQueries({ queryKey: keys.cronJobs })
      client.invalidateQueries({ queryKey: keys.cronLogs(id) })
    },
  })
}

// --- Notifications ---

const NOTIFICATIONS_PER_PAGE = 30

/** The newest notifications and the unread count, for the bell on every page. */
export const newestNotificationsQuery = queryOptions({
  queryKey: keys.newestNotifications,
  queryFn: () => api.get<NotificationPage>('/api/notifications?limit=20'),
})

/** What a filter of the panel shows, newest first; each next page is older. */
export const notificationsQuery = (filter: NotificationFilter) =>
  infiniteQueryOptions({
    queryKey: keys.notificationList(filter),
    queryFn: ({ pageParam }) => {
      const params = new URLSearchParams({ filter, limit: String(NOTIFICATIONS_PER_PAGE) })
      if (pageParam !== null) params.set('before', String(pageParam))
      return api.get<NotificationPage>(`/api/notifications?${params}`)
    },
    initialPageParam: null as number | null,
    getNextPageParam: (last) => last.next_before,
  })

/**
 * Mark one or all notifications as read. The page shows them as read while
 * this is pending ({@link usePendingReads}), so a failure needs no undoing, and
 * it is pending until the lists have what the daemon stored.
 */
export const readNotificationsMutation = (client: QueryClient, onError: (error: Error) => void) =>
  mutationOptions({
    mutationKey: keys.readNotifications,
    mutationFn: (read: Read) =>
      'id' in read
        ? api.post<unknown>(`/api/notifications/${read.id}/read`)
        : api.post<unknown>('/api/notifications/read', { up_to: read.upTo }),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.notifications }),
    onError,
  })

export function useReadNotifications(onError: (error: Error) => void) {
  return useMutation(readNotificationsMutation(useQueryClient(), onError))
}

/** What is being marked as read right now, to show it as read already. */
export function usePendingReads(): Read[] {
  return useMutationState({
    filters: { mutationKey: keys.readNotifications, status: 'pending' },
    select: (mutation) => mutation.state.variables as Read,
  })
}
