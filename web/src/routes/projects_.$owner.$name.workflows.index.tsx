import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { WorkflowsTab } from '@/features/workflows/workflows-tab'

export const Route = createFileRoute('/projects_/$owner/$name/workflows/')({
  validateSearch: (search: Record<string, unknown>): { page?: number } => {
    const page = Number(search.page)
    return Number.isInteger(page) && page > 1 ? { page } : {}
  },
  component: WorkflowsRoute,
})

function WorkflowsRoute() {
  const { page = 1 } = Route.useSearch()
  const navigate = useNavigate({ from: '/projects/$owner/$name/workflows/' })
  return (
    <WorkflowsTab
      page={page}
      onPage={(next) => void navigate({ search: next > 1 ? { page: next } : {} })}
    />
  )
}
