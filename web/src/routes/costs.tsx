import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { CostsPage } from '@/features/costs/costs-page'
import { costsSearch } from '@/lib/costs'

export const Route = createFileRoute('/costs')({
  validateSearch: costsSearch,
  component: CostsRoute,
})

function CostsRoute() {
  const { project } = Route.useSearch()
  const navigate = useNavigate({ from: '/costs' })
  return (
    <CostsPage
      project={project}
      onProject={(next) => void navigate({ search: (s) => ({ ...s, project: next }) })}
    />
  )
}
