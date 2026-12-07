import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { MonitorPage } from '@/features/workflows/monitor-page'

export const Route = createFileRoute('/projects_/$owner/$name/runs/$runId')({
  params: {
    parse: (p) => ({ runId: Number(p.runId) }),
    stringify: (p) => ({ runId: String(p.runId) }),
  },
  validateSearch: (search: Record<string, unknown>): { node?: string } =>
    typeof search.node === 'string' && search.node ? { node: search.node } : {},
  component: MonitorRoute,
})

function MonitorRoute() {
  const { runId } = Route.useParams()
  const { node } = Route.useSearch()
  const navigate = useNavigate({ from: '/projects/$owner/$name/runs/$runId' })
  return (
    <MonitorPage
      key={runId}
      id={runId}
      node={node}
      onNode={(next) => void navigate({ search: next ? { node: next } : {}, replace: true })}
    />
  )
}
