import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { RolePage } from '@/features/agents/role-page'
import { isRoleTab, type RoleTab } from '@/lib/agents'

export const Route = createFileRoute('/agents/roles/$id')({
  validateSearch: (search: Record<string, unknown>): { tab?: RoleTab } =>
    isRoleTab(search.tab) && search.tab !== 'overview' ? { tab: search.tab } : {},
  component: RoleRoute,
})

function RoleRoute() {
  const { id } = Route.useParams()
  const { tab = 'overview' } = Route.useSearch()
  const navigate = useNavigate({ from: '/agents/roles/$id' })
  return (
    <RolePage
      key={id}
      id={id}
      tab={tab}
      onTab={(next) =>
        void navigate({ search: next === 'overview' ? {} : { tab: next }, replace: true })
      }
    />
  )
}
