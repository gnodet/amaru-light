import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { ResourcesPage } from '@/features/agents/resources-page'
import type { ResourceKind } from '@/lib/api/types'
import { isResourceKind } from '@/lib/agents'

export const Route = createFileRoute('/agents/resources/')({
  validateSearch: (search: Record<string, unknown>): { kind?: ResourceKind; q?: string } => ({
    ...(isResourceKind(search.kind) ? { kind: search.kind } : {}),
    ...(typeof search.q === 'string' && search.q ? { q: search.q } : {}),
  }),
  component: ResourcesRoute,
})

function ResourcesRoute() {
  const { kind, q = '' } = Route.useSearch()
  const navigate = useNavigate({ from: '/agents/resources/' })
  return (
    <ResourcesPage
      kind={kind}
      query={q}
      onKind={(next) => void navigate({ search: (s) => ({ ...s, kind: next }) })}
      onQuery={(next) =>
        void navigate({ search: (s) => ({ ...s, q: next || undefined }), replace: true })
      }
    />
  )
}
