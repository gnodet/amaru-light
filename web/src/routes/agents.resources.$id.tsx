import { createFileRoute } from '@tanstack/react-router'
import { ResourcePage } from '@/features/agents/resource-page'

export const Route = createFileRoute('/agents/resources/$id')({
  component: ResourceRoute,
})

function ResourceRoute() {
  const { id } = Route.useParams()
  return <ResourcePage key={id} id={id} />
}
