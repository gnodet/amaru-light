import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { DesignerPage } from '@/features/workflows/designer-page'

interface DesignerSearch {
  v?: number
  node?: string
}

export const Route = createFileRoute('/projects_/$owner/$name/workflows/$id')({
  validateSearch: (search: Record<string, unknown>): DesignerSearch => {
    const v = Number(search.v)
    return {
      ...(Number.isInteger(v) && v > 0 ? { v } : {}),
      ...(typeof search.node === 'string' && search.node ? { node: search.node } : {}),
    }
  },
  component: DesignerRoute,
})

function DesignerRoute() {
  const { id } = Route.useParams()
  const search = Route.useSearch()
  const navigate = useNavigate({ from: '/projects/$owner/$name/workflows/$id' })
  return (
    <DesignerPage
      key={id}
      id={id}
      version={search.v}
      node={search.node}
      onSearch={(next) => void navigate({ search: next, replace: true })}
    />
  )
}
