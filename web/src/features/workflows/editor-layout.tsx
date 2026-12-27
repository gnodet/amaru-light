import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ArrowLeft, FolderGit2, History, PenTool } from 'lucide-react'
import { createContext, use, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { NotificationBell } from '@/components/app/notifications'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { ProjectContext } from '@/features/projects/project-context'
import { infoQuery } from '@/lib/api/queries'
import { workflowQuery, workflowRunsQuery } from '@/lib/api/workflow-queries'
import { useDocumentTitle } from '@/lib/use-document-title'
import { cn } from '@/lib/utils'

export type EditorTab = 'design' | 'runs'

/** Where a tab of the editor puts its actions: the top bar's right side. */
const ActionsSlot = createContext<HTMLElement | null>(null)

/** Render the tab's actions in the editor's top bar. */
export function EditorActions({ children }: { children: ReactNode }) {
  const slot = use(ActionsSlot)
  return slot ? createPortal(children, slot) : null
}

interface Props {
  owner: string
  name: string
  id: string
  tab: EditorTab
  children: ReactNode
}

const tabClass = (active: boolean) =>
  cn(
    'flex h-14 items-center gap-1.5 border-b-2 px-3 text-control',
    active
      ? 'border-primary text-foreground'
      : 'border-transparent text-muted-foreground hover:text-foreground',
  )

function Tabs({ owner, name, id, tab, runs }: Omit<Props, 'children'> & { runs?: number }) {
  const params = { owner, name, id }
  return (
    <nav aria-label="Workflow" className="flex items-center">
      <Link
        to="/projects/$owner/$name/workflows/$id"
        params={params}
        className={tabClass(tab === 'design')}
        aria-current={tab === 'design' ? 'page' : undefined}
      >
        <PenTool className="size-4" aria-hidden="true" />
        Design
      </Link>
      <Link
        to="/projects/$owner/$name/workflows/$id/runs"
        params={params}
        className={tabClass(tab === 'runs')}
        aria-current={tab === 'runs' ? 'page' : undefined}
      >
        <History className="size-4" aria-hidden="true" />
        Runs{runs === undefined ? null : ` · ${runs}`}
      </Link>
    </nav>
  )
}

function Status({ id }: { id: string }) {
  const flow = useQuery(workflowQuery(id)).data?.workflow
  if (!flow) return null
  if (flow.builtin) return <Badge tone="neutral">Built-in</Badge>
  if (flow.draft) return <Badge tone="warning">draft v{flow.draft}</Badge>
  return flow.published ? <Badge tone="success">v{flow.published} published</Badge> : null
}

/** A workflow full screen: no app shell, a top bar with Design and Runs. */
export function EditorLayout({ owner, name, id, tab, children }: Props) {
  const repo = `${owner}/${name}`
  const info = useQuery(infoQuery)
  const flow = useQuery(workflowQuery(id)).data?.workflow
  const runs = useQuery(workflowRunsQuery(repo, id, 'all')).data?.total
  const [slot, setSlot] = useState<HTMLElement | null>(null)
  const project = info.data?.projects.find((p) => p.repo.toLowerCase() === repo.toLowerCase())
  useDocumentTitle(`${flow?.name ?? id} · ${tab === 'runs' ? 'Runs' : 'Design'}`)

  let body: ReactNode
  if (info.isError) body = <ErrorState error={info.error} retry={() => void info.refetch()} />
  else if (!info.data) body = <Skeleton className="m-6 h-96" />
  else if (!project)
    body = (
      <EmptyState icon={FolderGit2} title={`${repo} is not a project of this daemon`}>
        <Link to="/projects" className="text-primary hover:underline">
          See the projects it has
        </Link>
      </EmptyState>
    )
  else
    body = (
      <ProjectContext value={{ project, info: info.data, owner, name }}>{children}</ProjectContext>
    )

  return (
    <div className="flex h-dvh flex-col bg-background">
      <header className="flex h-14 shrink-0 items-center gap-3 border-b border-border bg-card px-4">
        <Button variant="ghost" size="icon-sm" asChild>
          <Link
            to="/projects/$owner/$name/workflows"
            params={{ owner, name }}
            aria-label="Back to workflows"
          >
            <ArrowLeft />
          </Link>
        </Button>
        <div className="flex min-w-0 flex-col">
          <span className="truncate text-caption text-muted-foreground">
            <span className="font-mono">{repo}</span> · Workflows
          </span>
          <span className="flex min-w-0 items-center gap-2">
            <h1 className="truncate text-control font-semibold">{flow?.name ?? id}</h1>
            <Status id={id} />
          </span>
        </div>
        <div className="flex-1" />
        <Tabs owner={owner} name={name} id={id} tab={tab} runs={runs} />
        <div className="flex-1" />
        <div ref={setSlot} className="flex items-center gap-2" />
        <NotificationBell />
      </header>
      <main className="flex min-h-0 flex-1 flex-col">
        <ActionsSlot value={slot}>{body}</ActionsSlot>
      </main>
    </div>
  )
}
