import { createFileRoute } from '@tanstack/react-router'
import { RolePage } from '@/features/agents/role-page'

export const Route = createFileRoute('/agents/roles/$id')({
  component: RoleRoute,
})

function RoleRoute() {
  const { id } = Route.useParams()
  return <RolePage key={id} id={id} />
}
