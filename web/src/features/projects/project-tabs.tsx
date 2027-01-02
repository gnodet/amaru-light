import { useQuery } from '@tanstack/react-query'
import { Link, Outlet, useLocation } from '@tanstack/react-router'
import {
  ExternalLink,
  FolderGit2,
  GitPullRequest,
  LayoutDashboard,
  ListTodo,
  Settings2,
  Workflow,
} from 'lucide-react'
import { EmptyState, ErrorState, PageHeader } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { PausedProjects } from '@/features/tickets/paused-projects'
import { UsageLimits } from '@/features/tickets/usage-limits'
import { infoQuery, ticketCountsQuery } from '@/lib/api/queries'
import { githubUrl } from '@/lib/github'
import type { Project } from '@/lib/api/types'
import { ProjectContext } from './project-context'

const TABS = [
  { value: 'overview', label: 'Overview', icon: LayoutDashboard, to: '/projects/$owner/$name' },
  { value: 'tasks', label: 'Tasks', icon: ListTodo, to: '/projects/$owner/$name/tasks' },
  {
    value: 'reviews',
    label: 'Reviews',
    icon: GitPullRequest,
    to: '/projects/$owner/$name/reviews',
  },
  {
    value: 'workflows',
    label: 'Workflows',
    icon: Workflow,
    to: '/projects/$owner/$name/workflows',
  },
  { value: 'settings', label: 'Settings', icon: Settings2, to: '/projects/$owner/$name/settings' },
] as const

type Tab = (typeof TABS)[number]['value']

/** The tab the address names: /projects/owner/name/<tab>; a run is a workflow's. */
function tabOf(pathname: string): Tab {
  const segment = pathname.split('/')[4]
  return TABS.find((t) => t.value === segment)?.value ?? 'overview'
}

/** Links out: the repository, the fork, the issues, the Jira project. */
function Links({ project: p, web }: { project: Project; web: string }) {
  const s = p.settings
  const links = [
    { href: `${web}/${s.repo}`, label: 'Repository' },
    s.fork ? { href: `${web}/${s.fork}`, label: 'Fork' } : null,
    s.tickets_from ? { href: `${web}/${s.tickets_from}`, label: 'Issues' } : null,
    s.jira
      ? { href: `${s.jira.url.replace(/\/$/, '')}/browse/${s.jira.project}`, label: 'Jira' }
      : null,
  ].filter((l) => l !== null)
  return (
    <div className="flex flex-wrap gap-2">
      {links.map((l) => (
        <Button key={l.label} size="sm" asChild>
          <a href={l.href} target="_blank" rel="noopener noreferrer">
            {l.label}
            <ExternalLink />
          </a>
        </Button>
      ))}
    </div>
  )
}

function describeProject(p: Project): string {
  if (p.settings.jira)
    return `Tickets from Jira ${p.settings.jira.project}; pull requests to ${p.fork ?? p.repo}.`
  return p.fork ? `Pushes to the fork ${p.fork}.` : 'Pushes to the repository.'
}

/** One project: a header, then its Overview, Tasks, Workflows and Settings tabs. */
export function ProjectTabs({ owner, name }: { owner: string; name: string }) {
  const repo = `${owner}/${name}`
  const info = useQuery(infoQuery)
  const counts = useQuery(ticketCountsQuery(repo))
  const tab = tabOf(useLocation({ select: (l) => l.pathname }))
  const project = info.data?.projects.find((p) => p.repo.toLowerCase() === repo.toLowerCase())
  const crumbs = [{ label: 'Projects', to: '/projects' }, { label: repo }]

  if (!info.data || !project) {
    return (
      <>
        <PageHeader title={repo} crumbs={crumbs} />
        {info.isError ? (
          <ErrorState error={info.error} retry={() => void info.refetch()} />
        ) : !info.data ? (
          <Skeleton className="h-64" />
        ) : (
          <Card>
            <EmptyState icon={FolderGit2} title={`${repo} is not a project of this daemon`}>
              <Link to="/projects" className="text-primary hover:underline">
                See the projects it has
              </Link>
            </EmptyState>
          </Card>
        )}
      </>
    )
  }

  return (
    <>
      <PageHeader
        title={<span className="font-mono">{project.repo}</span>}
        documentTitle={project.repo}
        crumbs={crumbs}
        description={describeProject(project)}
        actions={<Links project={project} web={githubUrl(info.data?.daemon.github_host)} />}
      />
      <PausedProjects info={info.data} repo={project.repo} />
      <UsageLimits limits={project.usage_limits} />
      <Tabs value={tab} activationMode="manual">
        <TabsList aria-label="Project">
          {TABS.map(({ value, label, icon: Icon, to }) => (
            <TabsTrigger key={value} value={value} asChild>
              <Link to={to} params={{ owner, name }}>
                <Icon aria-hidden="true" />
                {label}
                {value === 'tasks' && counts.data ? (
                  <Badge tone="muted" className="tabular-nums">
                    {counts.data.total}
                  </Badge>
                ) : null}
              </Link>
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value={tab}>
          <ProjectContext value={{ project, info: info.data, owner, name }}>
            <Outlet />
          </ProjectContext>
        </TabsContent>
      </Tabs>
    </>
  )
}
