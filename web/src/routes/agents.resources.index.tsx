import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { ResourcesPage } from '@/features/agents/resources-page'
import type { ResourceKind } from '@/lib/api/types'
import { isResourceKind } from '@/lib/agents'

export const Route = createFileRoute('/agents/resources/')({
  validateSearch: (search: Record<string, unknown>): { kind?: ResourceKind } =>
    isResourceKind(search.kind) ? { kind: search.kind } : {},
  component: ResourcesRoute,
})

function ResourcesRoute() {
  const { kind } = Route.useSearch()
  const navigate = useNavigate({ from: '/agents/resources/' })
  return (
    <ResourcesPage
      kind={kind}
      onKind={(next) => void navigate({ search: next ? { kind: next } : {} })}
    />
  )
}
