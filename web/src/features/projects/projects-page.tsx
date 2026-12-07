import { useQuery } from '@tanstack/react-query'
import { FolderGit2, Plus, Search, SearchX } from 'lucide-react'
import { useState } from 'react'
import { EmptyState, ErrorState, PageHeader } from '@/components/app/page'
import { Pagination } from '@/components/app/pagination'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { infoQuery } from '@/lib/api/queries'
import {
  PROJECT_PAGE_SIZES,
  filterProjects,
  pageOf,
  projectAgents,
  type ProjectSearch,
} from '@/lib/projects'
import { AddProjectDialog } from '@/features/setup/dialogs'
import { ProjectRow } from './project-card'

const ALL = '__all__'

export function ProjectsPage({
  search,
  onSearch,
}: {
  search: ProjectSearch
  onSearch: (next: ProjectSearch, replace?: boolean) => void
}) {
  const info = useQuery(infoQuery)
  const perPage = search.per_page ?? PROJECT_PAGE_SIZES[0]
  const all = info.data?.projects ?? []
  const options = info.data?.agent_options ?? []
  const agents = projectAgents(all, options)
  const matches = filterProjects(all, search)
  const { items, page } = pageOf(matches, search.page ?? 1, perPage)
  const filtered = Boolean(search.q || search.agent)
  const [adding, setAdding] = useState(false)
  return (
    <>
      <PageHeader
        title="Projects"
        description="How each project's tickets are doing and the agent new tickets start with. Open a project for its settings."
        actions={
          <Button variant="primary" disabled={!options.length} onClick={() => setAdding(true)}>
            <Plus />
            Add project
          </Button>
        }
      />
      {adding ? <AddProjectDialog open onOpenChange={setAdding} options={options} /> : null}
      {info.isPending ? (
        <Skeleton className="h-96" />
      ) : !info.data ? (
        <ErrorState error={info.error} retry={() => void info.refetch()} />
      ) : !all.length ? (
        <EmptyState icon={FolderGit2} title="No projects are set up">
          Add one here, or declare it in the daemon file.
        </EmptyState>
      ) : (
        <div className="flex flex-col gap-4">
          <div className="flex flex-wrap items-center gap-3">
            <div className="relative w-full sm:w-72">
              <Search
                className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
                aria-hidden="true"
              />
              <Input
                type="search"
                className="pl-9"
                value={search.q ?? ''}
                placeholder="Search projects"
                aria-label="Search projects by repository, fork or Jira project"
                onChange={(e) => onSearch({ ...search, q: e.target.value, page: undefined }, true)}
              />
            </div>
            {agents.length > 1 ? (
              <Select
                value={search.agent ?? ALL}
                onValueChange={(v) =>
                  onSearch({ ...search, agent: v === ALL ? undefined : v, page: undefined })
                }
              >
                <SelectTrigger className="w-full sm:w-56" aria-label="Filter projects by agent">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={ALL}>All agents</SelectItem>
                  {agents.map((a) => (
                    <SelectItem key={a.key} value={a.key}>
                      {a.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            ) : null}
          </div>
          <Card className="overflow-hidden p-0">
            {items.length ? (
              <ul aria-label="Projects">
                {items.map((p) => (
                  <ProjectRow key={p.repo} project={p} options={options} />
                ))}
              </ul>
            ) : (
              <EmptyState icon={SearchX} title="No project matches the filters">
                <Button size="sm" variant="outline" onClick={() => onSearch({})}>
                  Clear filters
                </Button>
              </EmptyState>
            )}
            <Pagination
              page={page}
              perPage={perPage}
              total={matches.length}
              sizes={PROJECT_PAGE_SIZES}
              noun={filtered ? 'matching projects' : 'projects'}
              onPage={(next) => onSearch({ ...search, page: next })}
              onPerPage={(next) =>
                onSearch({
                  ...search,
                  per_page: next as ProjectSearch['per_page'],
                  page: undefined,
                })
              }
            />
          </Card>
        </div>
      )}
    </>
  )
}
