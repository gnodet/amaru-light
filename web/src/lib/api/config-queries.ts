// The setup and the settings the page can change: projects, runtimes, the
// daemon policy and secrets (src/web/config.rs, src/web/setup.rs).

import { queryOptions, useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { api } from './client'
import { keys } from './queries'
import type {
  AccessReport,
  Deleted,
  Policy,
  PolicyView,
  ProjectSettings,
  ProjectSpec,
  RepoLookup,
  RuntimeSpec,
  Secrets,
  SetupChecks,
  SetupState,
} from './types'

export const configKeys = {
  setup: ['setup'] as const,
  checks: ['setup', 'checks'] as const,
  policy: ['policy'] as const,
  secrets: ['secrets'] as const,
}

const enc = encodeURIComponent
const projectPath = (repo: string) => {
  const [owner = '', name = ''] = repo.split('/')
  return `/api/projects/${enc(owner)}/${enc(name)}`
}

export const setupQuery = queryOptions({
  queryKey: configKeys.setup,
  queryFn: () => api.get<SetupState>('/api/setup'),
})

/** Every check; runs tools, so only on demand. */
export const checksQuery = queryOptions({
  queryKey: configKeys.checks,
  queryFn: () => api.get<SetupChecks>('/api/setup/checks'),
  staleTime: 30_000,
})

/** Look a repository up as the daemon's account sees it. */
export function useRepoLookup() {
  return useMutation({
    mutationFn: (name: string) => api.get<RepoLookup>(`/api/setup/repo?name=${enc(name.trim())}`),
  })
}

export const policyQuery = queryOptions({
  queryKey: configKeys.policy,
  queryFn: () => api.get<PolicyView>('/api/settings/policy'),
})

export const secretsQuery = queryOptions({
  queryKey: configKeys.secrets,
  queryFn: () => api.get<Secrets>('/api/secrets'),
})

/** A stored change can alter anything the page shows about the daemon. */
/** Refetch what a settings change touches. Resolves once `/api/info` has
 *  refetched, so a mutation that returns it ends with the page up to date. */
function refreshConfig(client: QueryClient): Promise<void> {
  for (const key of [keys.runtimes, keys.accounts, keys.profiles, configKeys.setup]) {
    void client.invalidateQueries({ queryKey: key })
  }
  void client.invalidateQueries({ queryKey: configKeys.checks })
  return client.invalidateQueries({ queryKey: keys.info })
}

export function useCompleteSetup() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (how: 'finished' | 'skipped') =>
      api.post<{ completed_at: string; how: string }>('/api/setup/complete', { how }),
    onSuccess: () => refreshConfig(client),
  })
}

/** Create a project, or save the one `repo` names. */
export function useSaveProject(repo?: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (project: ProjectSpec) =>
      repo
        ? api.put<ProjectSettings>(projectPath(repo), project)
        : api.post<ProjectSettings>('/api/projects', project),
    onSuccess: () => refreshConfig(client),
  })
}

/** Check a project's access to GitHub and Jira now. The daemon keeps the
 *  report for the project card, so `/api/info` is refetched. Pass the repo
 *  to `mutate`: the wizard only knows it once the project is saved. */
export function useTestAccess() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (repo: string) => api.post<AccessReport>(`${projectPath(repo)}/access`),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.info }),
  })
}

export function useDeleteProject(repo: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(projectPath(repo)),
    onSuccess: () => refreshConfig(client),
  })
}

/** Create a runtime (the spec carries its name), or save the one `name` names. */
export function useSaveRuntime(name?: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (spec: RuntimeSpec) =>
      name
        ? api.put<unknown>(`/api/runtimes/${enc(name)}`, { ...spec, name: undefined })
        : api.post<unknown>('/api/runtimes', spec),
    onSuccess: () => refreshConfig(client),
  })
}

export function useDeleteRuntime(name: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.delete<Deleted>(`/api/runtimes/${enc(name)}`),
    onSuccess: () => refreshConfig(client),
  })
}

export function useSavePolicy() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (policy: Policy) => api.put<PolicyView>('/api/settings/policy', policy),
    onSuccess: (view) => {
      client.setQueryData(configKeys.policy, view)
      void refreshConfig(client)
    },
  })
}

export function useSetSecret() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ name, value }: { name: string; value: string }) =>
      api.put<{ name: string }>(`/api/secrets/${enc(name)}`, { value }),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: configKeys.secrets })
      void refreshConfig(client)
    },
  })
}

export function useDeleteSecret() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (name: string) => api.delete<Deleted>(`/api/secrets/${enc(name)}`),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: configKeys.secrets })
      void refreshConfig(client)
    },
  })
}
