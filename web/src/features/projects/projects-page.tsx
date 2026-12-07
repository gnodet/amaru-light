import { useQuery } from '@tanstack/react-query'
import { FolderGit2 } from 'lucide-react'
import { EmptyState, ErrorState, PageHeader } from '@/components/app/page'
import { Skeleton } from '@/components/ui/skeleton'
import { infoQuery } from '@/lib/api/queries'
import { ProjectCard } from './project-card'

export function ProjectsPage() {
  const info = useQuery(infoQuery)
  return (
    <>
      <PageHeader
        title="Projects"
        description="Every setting of the project files, defaults included, with its key in the file. Pick the agent for new tickets here; edit the files and restart the daemon to change the rest."
      />
      {info.isPending ? (
        <div className="grid gap-4 xl:grid-cols-2">
          <Skeleton className="h-96" />
          <Skeleton className="h-96" />
        </div>
      ) : !info.data ? (
        <ErrorState error={info.error} retry={() => void info.refetch()} />
      ) : !info.data.projects.length ? (
        <EmptyState icon={FolderGit2} title="No projects are set up">
          Add a project file to the daemon's settings and restart it.
        </EmptyState>
      ) : (
        <div className="grid items-start gap-4 xl:grid-cols-2">
          {info.data.projects.map((p) => (
            <ProjectCard key={p.repo} project={p} options={info.data.agent_options} />
          ))}
        </div>
      )}
    </>
  )
}
