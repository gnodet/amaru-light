// The workflow API as TanStack Query options and mutations.

import {
  keepPreviousData,
  queryOptions,
  useMutation,
  useQueryClient,
  type QueryClient,
} from '@tanstack/react-query'
import { api } from './client'
import { POLL } from './queries'
import type {
  Graph,
  Intervention,
  Issue,
  Mapping,
  Run,
  RunDetail,
  RunList,
  StepDetail,
  Workflow,
  WorkflowDetail,
  WorkflowVersion,
} from './workflow-types'

const enc = encodeURIComponent

export const wfKeys = {
  all: ['workflows'] as const,
  list: (repo: string) => ['workflows', 'list', repo] as const,
  workflow: (id: string) => ['workflows', id] as const,
  mappings: (repo: string) => ['workflows', 'mappings', repo] as const,
  runs: ['runs'] as const,
  runList: (params: string) => ['runs', 'list', params] as const,
  run: (id: number) => ['runs', id] as const,
  step: (run: number, step: number) => ['runs', run, 'steps', step] as const,
  interventions: (repo: string) => ['interventions', repo] as const,
}

const isActive = (run: Run | undefined) => run?.status === 'running' || run?.status === 'suspended'

export const workflowsQuery = (repo: string) =>
  queryOptions({
    queryKey: wfKeys.list(repo),
    queryFn: () => api.get<Workflow[]>(`/api/workflows?repo=${enc(repo)}`),
  })

export const workflowQuery = (id: string) =>
  queryOptions({
    queryKey: wfKeys.workflow(id),
    queryFn: () => api.get<WorkflowDetail>(`/api/workflows/${enc(id)}`),
  })

export const mappingsQuery = (repo: string) =>
  queryOptions({
    queryKey: wfKeys.mappings(repo),
    queryFn: () => api.get<Mapping[]>(`/api/projects/workflows?repo=${enc(repo)}`),
  })

export const runsQuery = (params: {
  repo: string
  active?: boolean
  page?: number
  perPage?: number
}) => {
  const perPage = params.perPage ?? 20
  const search = new URLSearchParams({
    repo: params.repo,
    limit: String(perPage),
    offset: String(((params.page ?? 1) - 1) * perPage),
  })
  if (params.active !== undefined) search.set('active', String(params.active))
  const qs = search.toString()
  return queryOptions({
    queryKey: wfKeys.runList(qs),
    queryFn: () => api.get<RunList>(`/api/runs?${qs}`),
    refetchInterval: POLL.list,
  })
}

export const runQuery = (id: number) =>
  queryOptions({
    queryKey: wfKeys.run(id),
    queryFn: () => api.get<RunDetail>(`/api/runs/${id}`),
    refetchInterval: (query) => (isActive(query.state.data?.run) ? POLL.stream : false),
  })

export const stepQuery = (run: number, step: number, live: boolean) =>
  queryOptions({
    queryKey: wfKeys.step(run, step),
    queryFn: () => api.get<StepDetail>(`/api/runs/${run}/steps/${step}`),
    refetchInterval: live ? POLL.stream : false,
  })

export const interventionsQuery = (repo: string) =>
  queryOptions({
    queryKey: wfKeys.interventions(repo),
    queryFn: () => api.get<Intervention[]>(`/api/interventions?repo=${enc(repo)}&open=true`),
    refetchInterval: POLL.list,
  })

/** The server's checks of a graph, as JSON without the positions. */
export const validateQuery = (graph: string) =>
  queryOptions({
    queryKey: ['workflows', 'validate', graph],
    queryFn: () =>
      api.post<{ valid: boolean; issues: Issue[] }>('/api/workflows/validate', {
        graph: JSON.parse(graph) as Graph,
      }),
    staleTime: Infinity,
    placeholderData: keepPreviousData,
  })

// ---------- mutations ----------

function refreshWorkflows(client: QueryClient) {
  void client.invalidateQueries({ queryKey: wfKeys.all })
}

function refreshRuns(client: QueryClient) {
  void client.invalidateQueries({ queryKey: wfKeys.runs })
  void client.invalidateQueries({ queryKey: ['interventions'] })
  void client.invalidateQueries({ queryKey: ['tickets'] })
}

export function useCreateWorkflow() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { name: string; description: string; repo: string; from?: string }) =>
      api.post<{ workflow: Workflow; version: WorkflowVersion }>('/api/workflows', body),
    onSuccess: () => refreshWorkflows(client),
  })
}

export function useRenameWorkflow(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { name: string; description: string }) =>
      api.patch<Workflow>(`/api/workflows/${enc(id)}`, body),
    onSuccess: () => refreshWorkflows(client),
  })
}

export function useArchiveWorkflow() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (id: string) => api.delete<{ archived: string }>(`/api/workflows/${enc(id)}`),
    onSuccess: () => refreshWorkflows(client),
  })
}

export function useSaveDraft(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { graph: Graph; note?: string }) =>
      api.put<WorkflowVersion>(`/api/workflows/${enc(id)}/draft`, body),
    onSuccess: () => refreshWorkflows(client),
  })
}

export function usePublish(id: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (version: number) =>
      api.post<WorkflowVersion>(`/api/workflows/${enc(id)}/versions/${version}/publish`),
    onSuccess: () => refreshWorkflows(client),
  })
}

export function useSetMappings(repo: string) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (mappings: Mapping[]) =>
      api.put<Mapping[]>('/api/projects/workflows', { repo, mappings }),
    onSuccess: (mappings) => {
      client.setQueryData(wfKeys.mappings(repo), mappings)
      refreshWorkflows(client)
    },
  })
}

export function useStartRun() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: { issue: string; workflow: string; agent?: string }) =>
      api.post<Run>('/api/runs', body),
    onSuccess: () => refreshRuns(client),
  })
}

export function useCancelRun(id: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: () => api.post<Run>(`/api/runs/${id}/cancel`),
    onSuccess: () => refreshRuns(client),
  })
}

export function useRetryStep(run: number) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (step: number) => api.post<unknown>(`/api/runs/${run}/steps/${step}/retry`),
    onSuccess: () => refreshRuns(client),
  })
}

export function useAnswer() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ id, response }: { id: number; response: Record<string, unknown> }) =>
      api.post<Intervention>(`/api/interventions/${id}/answer`, response),
    onSuccess: () => refreshRuns(client),
  })
}
