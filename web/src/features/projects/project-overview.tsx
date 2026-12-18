import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { Activity, Bot, ListChecks } from 'lucide-react'
import { Mono, Setting, Tags } from '@/components/app/settings-list'
import { Badge } from '@/components/ui/badge'
import { GroupCounters } from '@/features/tickets/group-counters'
import { ticketCountsQuery } from '@/lib/api/queries'
import type { Project } from '@/lib/api/types'
import { countsToGroups } from '@/lib/tickets'
import { AccessCard } from './access-status'
import { ActivityList } from './project-activity'
import { useProject } from './project-context'
import { ProjectWorktrees } from './project-worktrees'
import { Section } from './section'

interface AgentUse {
  name: string
  roles: string[]
  open: number
}

/** The project's default agent, its reviewer, and the agents its tickets were switched to. */
function agentsInUse(p: Project, byAgent: Record<string, number>): AgentUse[] {
  const roles = new Map<string, string[]>()
  const add = (name: string, role: string) => roles.set(name, [...(roles.get(name) ?? []), role])
  add(p.agent, 'new tickets')
  const r = p.settings.review
  if (r.self === 'other_agent' && r.reviewer_agent) add(r.reviewer_agent, 'reviewer')
  for (const name of Object.keys(byAgent)) if (!roles.has(name)) add(name, 'switched tickets')
  return [...roles].map(([name, rs]) => ({ name, roles: rs, open: byAgent[name] ?? 0 }))
}

function AgentsInUse({ byAgent }: { byAgent: Record<string, number> | undefined }) {
  const { project: p, info, owner, name } = useProject()
  return (
    <Section
      icon={Bot}
      title="Agents in use"
      description="The agent new tickets get, the reviewer, and agents tickets were switched to, with their unfinished tickets."
    >
      <ul className="flex flex-col divide-y divide-border">
        {agentsInUse(p, byAgent ?? {}).map((a) => {
          const ready = info.agents[a.name]
          const config = info.daemon.agents[a.name]
          return (
            <li key={a.name} className="flex flex-wrap items-center gap-x-3 gap-y-1.5 py-3">
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                <span className="flex flex-wrap items-center gap-2">
                  <span className="font-mono text-control">{a.name}</span>
                  {config ? <Badge tone="muted">{config.driver}</Badge> : null}
                  {ready ? (
                    <Badge tone={ready.ready ? 'success' : 'warning'} title={ready.detail}>
                      {ready.ready ? 'signed in' : 'not signed in'}
                    </Badge>
                  ) : null}
                </span>
                <span className="text-label text-muted-foreground">{a.roles.join(' · ')}</span>
              </div>
              <Link
                to="/projects/$owner/$name/tasks"
                params={{ owner, name }}
                search={{ agent: a.name }}
                className="text-label text-primary hover:underline"
              >
                {a.open} unfinished {a.open === 1 ? 'ticket' : 'tickets'}
              </Link>
            </li>
          )
        })}
      </ul>
    </Section>
  )
}

/** The few settings that say how the project works, with a link to all of them. */
function AtAGlance() {
  const { project: p, owner, name } = useProject()
  const s = p.settings
  return (
    <Section icon={ListChecks} title="At a glance">
      <dl className="flex flex-col divide-y divide-border">
        <Setting name="Tickets from" yaml={s.jira ? 'jira' : 'tickets_from'}>
          {s.jira ? `Jira ${s.jira.project}` : <Mono value={s.tickets_from ?? p.repo} />}
        </Setting>
        <Setting name="Pull requests to" yaml="base_branch">
          <Mono value={`${p.fork ?? p.repo} → ${s.base_branch}`} />
        </Setting>
        <Setting name="Picks up labels" yaml="intake.labels">
          <Tags values={s.intake.labels} />
        </Setting>
        <Setting name="Checks" yaml="checks">
          {s.checks.length ? <Tags values={s.checks.map((c) => c.name)} /> : 'None'}
        </Setting>
      </dl>
      <Link
        to="/projects/$owner/$name/settings"
        params={{ owner, name }}
        className="mt-3 inline-block text-label text-primary hover:underline"
      >
        Every setting
      </Link>
    </Section>
  )
}

/** The project's first tab: counters, agents, setup, worktrees and recent events. */
export function ProjectOverview() {
  const { project, info, owner, name } = useProject()
  const counts = useQuery(ticketCountsQuery(project.repo))
  const navigate = useNavigate()
  return (
    <>
      <GroupCounters
        counts={counts.data ? countsToGroups(counts.data.by_state, info.states) : null}
        selected={undefined}
        onSelect={(group) =>
          void navigate({
            to: '/projects/$owner/$name/tasks',
            params: { owner, name },
            search: { group },
          })
        }
      />
      <div className="grid items-start gap-4 lg:grid-cols-2">
        <div className="flex flex-col gap-4">
          <AgentsInUse byAgent={counts.data?.by_agent} />
          <AtAGlance />
          <AccessCard project={project} />
          <ProjectWorktrees />
        </div>
        <Section
          icon={Activity}
          title="Recent activity"
          description="What the daemon and the agents did on this project's tickets, newest first."
        >
          <ActivityList repo={project.repo} />
        </Section>
      </div>
    </>
  )
}
