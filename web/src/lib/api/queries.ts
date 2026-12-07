// Every API call the page makes, as TanStack Query options and mutations.

import {
  infiniteQueryOptions,
  keepPreviousData,
  queryOptions,
  useMutation,
  useQueryClient,
  type QueryClient,
} from '@tanstack/react-query'
import { api, ApiError } from './client'
import type {
  Account,
  Claimed,
  Cleaned,
  DefaultAgentResult,
  Deleted,
  Info,
  InstallResult,
  LoginStatus,
  LoginView,
  Pending,
  Profile,
  ProfileSpec,
  ProjectEvents,
  Resource,
  ResourceKind,
  ResourceSpec,
  ResourceVersion,
  Role,
  RoleSpec,
  Runtimes,
  Ticket,
  TicketCounts,
  TicketPage,
  TicketEvent,
  Worktrees,
} from './types'

/** How often the pages ask again, as the old page did. */
export const POLL = {
  list: 5_000,
  ticket: 3_000,
  stream: 1_500,
} as const

export const keys = {
  info: ['info'] as const,
  tickets: ['tickets'] as const,
  ticketPage: (params: string) => ['tickets', 'page', params] as const,
  ticketCounts: (repo: string | undefined) => ['tickets', 'counts', repo ?? ''] as const,
  projectEvents: (repo: string) => ['projects', repo, 'events'] as const,
  ticket: (id: number) => ['tickets', id] as const,
  events: (id: number) => ['tickets', id, 'events'] as const,
  pending: (id: number) => ['tickets', id, 'pending'] as const,
  runtimes: ['runtimes'] as const,
  install: (name: string) => ['install', name] as const,
  accounts: ['accounts'] as const,
  accountStatus: (id: string) => ['account-status', id] as const,
  login: (id: string) => ['login', id] as const,
  roles: ['roles'] as const,
  role: (id: string) => ['roles', id] as const,
  resources: ['resources'] as const,
  resourceList: (kind: string) => ['resources', 'list', kind] as const,
  resource: (id: string) => ['resources', id] as const,
  versions: (id: string) => ['resources', id, 'versions'] as const,
  profiles: ['profiles'] as const,
  worktrees: ['worktrees'] as const,
}

const runtimePath = (name: string) => `/api/runtimes/${encodeURIComponent(name)}`
const accountPath = (id: string) => `/api/accounts/${encodeURIComponent(id)}`
const enc = encodeURIComponent

export const infoQuery = queryOptions({
  queryKey: keys.info,
  queryFn: () => api.get<Info>('/api/info'),
  refetchInterval: POLL.list,
})

/** One page of tickets; `params` from `ticketParams`. The old page stays up while the next loads. */
export const ticketPageQuery = (params: string) =>
  queryOptions({
    queryKey: keys.ticketPage(params),
    queryFn: () => api.get<TicketPage>(`/api/tickets?${params}`),
    refetchInterval: POLL.list,
    placeholderData: keepPreviousData,
  })

/** Every ticket by state, and the unfinished ones by agent; of one project or of all. */
export const ticketCountsQuery = (repo?: string) =>
  queryOptions({
    queryKey: keys.ticketCounts(repo),
    queryFn: () =>
      api.get<TicketCounts>(
        repo ? `/api/tickets/counts?repo=${encodeURIComponent(repo)}` : '/api/tickets/counts',
      ),
    refetchInterval: POLL.list,
  })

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
    refetchInterval: POLL.list,
  })

export const ticketQuery = (id: number) =>
  queryOptions({
    queryKey: keys.ticket(id),
    queryFn: () => api.get<Ticket>(`/api/tickets/${id}`),
    refetchInterval: POLL.ticket,
  })

export const pendingQuery = (id: number) =>
  queryOptions({
    queryKey: keys.pending(id),
    queryFn: () => api.get<Pending>(`/api/tickets/${id}/pending`),
    refetchInterval: POLL.ticket,
  })

/**
 * The ticket's event log. Each fetch asks only for events after the last one
 * held, so a long timeline is downloaded once.
 */
export const eventsQuery = (client: QueryClient, id: number) =>
  queryOptions({
    queryKey: keys.events(id),
    queryFn: async () => {
      let all = client.getQueryData<TicketEvent[]>(keys.events(id)) ?? []
      // The daemon returns at most 1000 events a request.
      for (;;) {
        const after = all.at(-1)?.id ?? 0
        const fresh = await api.get<TicketEvent[]>(`/api/tickets/${id}/events?after=${after}`)
        if (!fresh.length) return all
        all = [...all, ...fresh]
        if (fresh.length < 1000) return all
      }
    },
    refetchInterval: POLL.ticket,
  })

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
    // The list carries the session; mutations and polling keep it fresh.
    staleTime: Infinity,
    refetchInterval: (query) => (query.state.data?.view.running ? POLL.stream : false),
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
    staleTime: Infinity,
  })

export const loginQuery = (id: string, initial: LoginView | null) =>
  queryOptions({
    queryKey: keys.login(id),
    queryFn: () => orNone(api.get<LoginView>(`${accountPath(id)}/login`)),
    initialData: initial,
    // The list carries the session; mutations and polling keep it fresh.
    staleTime: Infinity,
    refetchInterval: (query) => (query.state.data?.running ? POLL.stream : false),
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

export const worktreesQuery = queryOptions({
  queryKey: keys.worktrees,
  queryFn: () => api.get<Worktrees>('/api/worktrees'),
  // Measuring walks every file: only on demand.
  staleTime: Infinity,
})

// ---------- mutations ----------

export function useClaim() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { issue: string; analyze: boolean; agent: string }) =>
      api.post<Claimed>('/api/tickets', body),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.tickets }),
  })
}

export type TicketAction = 'unblock' | 'publish' | 'skip-checks' | 'cancel'

/** Refresh everything a change to one ticket shows up in. */
function refreshTicket(client: QueryClient, ticket: Ticket) {
  client.setQueryData(keys.ticket(ticket.id), ticket)
  void client.invalidateQueries({ queryKey: keys.ticket(ticket.id) })
  void client.invalidateQueries({ queryKey: ['tickets', 'page'] })
  void client.invalidateQueries({ queryKey: ['tickets', 'counts'] })
  void client.invalidateQueries({ queryKey: ['projects'] })
}

export function useTicketAction(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (action: TicketAction) => api.post<Ticket>(`/api/tickets/${id}/${action}`),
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

export function useChooseAgent(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (agent: string) => api.post<Ticket>(`/api/tickets/${id}/agent`, { agent }),
    onSuccess: (ticket) => refreshTicket(client, ticket),
  })
}

export function useDefaultAgent() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { repo: string; agent: string }) =>
      api.post<DefaultAgentResult>('/api/projects/agent', body),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.info }),
  })
}

export function useLogin(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ path, body }: { path: '' | '/input' | '/cancel'; body?: unknown }) =>
      api.post<LoginView>(`${accountPath(id)}/login${path}`, body),
    onSuccess: (view) => client.setQueryData(keys.login(id), view),
  })
}

export function useLogout(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.post<LoginStatus>(`${accountPath(id)}/logout`),
    onSuccess: (status) => {
      client.setQueryData(keys.accountStatus(id), status)
      void client.invalidateQueries({ queryKey: keys.info })
    },
  })
}

/** Refresh what lists accounts, roles, resources or profiles. */
function refreshAgents(client: QueryClient) {
  for (const key of [keys.accounts, keys.roles, keys.resources, keys.profiles, keys.runtimes]) {
    void client.invalidateQueries({ queryKey: key })
  }
  void client.invalidateQueries({ queryKey: keys.info })
}

export function useCreateAccount() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { name: string; driver: string; method: string }) =>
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

/** Save a role's fields, then the resources it makes available. */
export function useSaveRole(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: async ({ spec, resources }: { spec: RoleSpec; resources: string[] }) => {
      await api.put<Role>(`/api/roles/${enc(id)}`, spec)
      return api.put<Role>(`/api/roles/${enc(id)}/resources`, { resources })
    },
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

export function useClean() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (blocked: boolean) => api.post<Cleaned>('/api/worktrees/clean', { blocked }),
    onSettled: () => client.invalidateQueries({ queryKey: keys.worktrees }),
  })
}
