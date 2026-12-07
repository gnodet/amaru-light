import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { ProjectsPage } from '@/features/projects/projects-page'
import { projectSearch, type ProjectSearch } from '@/lib/projects'

export const Route = createFileRoute('/projects')({
  validateSearch: projectSearch,
  component: ProjectsRoute,
})

function ProjectsRoute() {
  const search = Route.useSearch()
  const navigate = useNavigate({ from: '/projects' })
  // A new filter starts again from the first page; typing replaces the history entry.
  const go = (next: ProjectSearch, replace = false) =>
    void navigate({ search: projectSearch({ ...next }), replace })
  return <ProjectsPage search={search} onSearch={go} />
}
