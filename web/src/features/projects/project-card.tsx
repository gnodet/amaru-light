import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { FolderGit2, GitFork, Hand } from 'lucide-react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { toast } from '@/components/ui/toast'
import { infoQuery, ticketCountsQuery, useDefaultAgent } from '@/lib/api/queries'
import type { AgentOption, CheckSettings, Project } from '@/lib/api/types'
import { optionLabel, optionSummary } from '@/lib/agents'
import { reactionLabel, spanLabel } from '@/lib/settings'
import { countsToGroups, selfReviewLabel } from '@/lib/tickets'
import { AgentSelect } from '../agent-select'
import { Mono, none, Section, Setting, Tags, YesNo } from '@/components/app/settings-list'

/** A link to a project's page. */
export function ProjectLink({ repo, className }: { repo: string; className?: string }) {
  const [owner = '', name = ''] = repo.split('/')
  return (
    <Link to="/projects/$owner/$name" params={{ owner, name }} className={className}>
      {repo}
    </Link>
  )
}

/** "3 in progress · 1 blocked · 12 finished", from the daemon's counts. */
function CountLine({ repo }: { repo: string }) {
  const { data: counts } = useQuery(ticketCountsQuery(repo))
  const { data: info } = useQuery(infoQuery)
  if (!counts) return null
  const g = countsToGroups(counts.by_state, info?.states)
  const parts = [
    g.active ? `${g.active} in progress` : null,
    g.review ? `${g.review} awaiting review` : null,
    g.blocked ? `${g.blocked} need you` : null,
    g.done ? `${g.done} finished` : null,
  ].filter(Boolean)
  return (
    <p className="text-label text-muted-foreground">
      {parts.length ? parts.join(' · ') : 'No tickets yet'}
    </p>
  )
}

/** The agent new tickets of a project get; tickets that started keep theirs. */
function DefaultAgent({ project: p, options }: { project: Project; options: AgentOption[] }) {
  const choose = useDefaultAgent()
  const configured = p.configured_agent || p.agent
  const note =
    p.agent === configured
      ? 'From the project file. New tickets get it; each ticket can switch on its page.'
      : `Chosen here; the project file says ${optionLabel(options, configured)}. New tickets get it; tickets that started keep theirs.`
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-2">
        {options.length < 2 ? (
          <span>{optionLabel(options, p.agent)}</span>
        ) : (
          <div className="w-56">
            <AgentSelect
              options={options}
              value={p.agent}
              label={`Agent for new tickets of ${p.repo}`}
              disabled={choose.isPending}
              onChange={(agent) =>
                choose.mutate(
                  { repo: p.repo, agent },
                  {
                    onSuccess: (r) =>
                      toast.success(
                        `New tickets of ${p.repo} get ${optionLabel(options, r.agent)}`,
                      ),
                    onError: (e) => toast.error('Could not change the agent', errorText(e)),
                  },
                )
              }
            />
          </div>
        )}
        {p.waiting_for_sign_in.length ? (
          <Badge tone="warning">
            <Hand aria-hidden="true" />
            {p.waiting_for_sign_in.join(', ')} not signed in
          </Badge>
        ) : null}
      </div>
      <p className="text-body-sm text-muted-foreground">{optionSummary(p.agent_detail)}</p>
      <p className="text-label font-normal text-muted-foreground">{note}</p>
    </div>
  )
}

function General({ project: p }: { project: Project }) {
  const s = p.settings
  return (
    <Section title="Repository">
      <Setting name="Base branch" yaml="base_branch">
        <Mono value={s.base_branch} />
      </Setting>
      <Setting name="Branch prefix" yaml="branch_prefix">
        <Mono value={s.branch_prefix} />
      </Setting>
      <Setting name="Pushes to" yaml="fork">
        <Mono value={s.fork ?? s.repo} />
      </Setting>
      <Setting name="Tickets from" yaml="tickets_from">
        {s.jira ? (
          'Jira (below)'
        ) : s.tickets_from ? (
          <>
            Issues and pull requests of <Mono value={s.tickets_from} />; writes their tests here
          </>
        ) : (
          'GitHub issues of this repository'
        )}
      </Setting>
    </Section>
  )
}

function Jira({ project: p }: { project: Project }) {
  const j = p.settings.jira
  if (!j) return null
  return (
    <Section title="Jira">
      <Setting name="Server" yaml="jira.url">
        <a href={j.url} className="text-primary underline-offset-4 hover:underline">
          {j.url}
        </a>
      </Setting>
      <Setting name="Project" yaml="jira.project">
        <Mono value={j.project} />
      </Setting>
      <Setting name="Token" yaml="jira.token_env">
        <span className="flex flex-wrap items-center gap-2">
          <Mono value={j.token_env} />
          <Badge tone={p.jira_token_set ? 'success' : 'warning'}>
            {p.jira_token_set ? 'set' : 'not set'}
          </Badge>
        </span>
      </Setting>
      <Setting name="User" yaml="jira.user">
        {j.user ?? 'none: the token is sent as a bearer token'}
      </Setting>
      <Setting name="Extra issues" yaml="jira.jql">
        <Mono value={j.jql} />
      </Setting>
      <Setting name="Comments" yaml="jira.comment">
        <YesNo value={j.comment} yes="When work starts, stops or has a pull request" no="Never" />
      </Setting>
    </Section>
  )
}

function Intake({ project: p }: { project: Project }) {
  const i = p.settings.intake
  return (
    <Section title="Intake">
      <Setting name="Picks up labels" yaml="intake.labels">
        <Tags values={i.labels} />
      </Setting>
      <Setting name="Analyzes label" yaml="intake.analyze_label">
        <Tags values={i.analyze_label ? [i.analyze_label] : []} />
      </Setting>
      <Setting name="Picks up assignee" yaml="intake.assignee">
        {i.assignee ?? none}
      </Setting>
      <Setting name="Skips labels" yaml="intake.skip_labels">
        <Tags values={i.skip_labels} />
      </Setting>
      <Setting name="First labels" yaml="intake.priority_labels">
        <Tags values={i.priority_labels} />
      </Setting>
    </Section>
  )
}

function Agent({ project: p, options }: { project: Project; options: AgentOption[] }) {
  return (
    <Section title="Agent">
      <Setting name="Agent" yaml="agent">
        <DefaultAgent project={p} options={options} />
      </Setting>
      <Setting name="Step timeout" yaml="step_timeout">
        {spanLabel(p.settings.step_timeout)}
      </Setting>
      <Setting name="Idle timeout" yaml="idle_timeout">
        {spanLabel(p.settings.idle_timeout)}
      </Setting>
    </Section>
  )
}

function ChecksList({ checks }: { checks: CheckSettings[] }) {
  if (!checks.length) return <span className="text-muted-foreground">None: nothing runs</span>
  return (
    <ul className="flex flex-col gap-2">
      {checks.map((c) => (
        <li key={c.name} className="flex flex-col gap-1 rounded-md border border-border p-2.5">
          <span className="flex flex-wrap items-center gap-2">
            <span className="font-medium">{c.name}</span>
            <span className="text-label text-muted-foreground">
              stops after {spanLabel(c.timeout)}
            </span>
            {c.remote ? (
              <Badge tone="info" title="Waits on work done elsewhere; a failure is not run again">
                remote
              </Badge>
            ) : null}
          </span>
          <code className="font-mono text-code break-all whitespace-pre-wrap">{c.run}</code>
        </li>
      ))}
    </ul>
  )
}

function Checks({ project: p }: { project: Project }) {
  return (
    <Section title="Checks">
      <Setting name="Checks" yaml="checks">
        <ChecksList checks={p.settings.checks} />
      </Setting>
      <Setting name="Fix rounds" yaml="max_fix_rounds">
        At most {p.settings.max_fix_rounds}, then the ticket blocks
      </Setting>
    </Section>
  )
}

function Review({ project: p }: { project: Project }) {
  const r = p.settings.review
  return (
    <Section title="Review">
      <Setting name="Self-review" yaml="review.self">
        {selfReviewLabel(r.self)}
        {r.self === 'other_agent' && r.reviewer_agent ? ` (${r.reviewer_agent})` : null}
      </Setting>
      <Setting name="Reviewer agent" yaml="review.reviewer_agent">
        {r.reviewer_agent ?? none}
      </Setting>
      <Setting name="Reviewers" yaml="review.reviewers">
        <Tags values={r.reviewers} />
      </Setting>
      <Setting name="Answers reviews" yaml="review.respond">
        <YesNo value={r.respond} yes="Yes" no="No" />
      </Setting>
      <Setting name="Review rounds" yaml="review.max_rounds">
        At most {r.max_rounds}
      </Setting>
      <Setting name="Fixes failed CI" yaml="review.fix_ci">
        <YesNo value={r.fix_ci} yes="Yes" no="No" />
      </Setting>
      <Setting name="Reaction" yaml="review.reaction">
        {reactionLabel(r.reaction)}
      </Setting>
    </Section>
  )
}

function Workspace({ project: p }: { project: Project }) {
  const keep = p.settings.workspace.keep_blocked
  return (
    <Section title="Workspace">
      <Setting name="Blocked worktrees" yaml="workspace.keep_blocked">
        {keep === 'forever' ? 'Kept until the ticket ends' : `Kept for ${spanLabel(keep)}`}
      </Setting>
    </Section>
  )
}

export function ProjectCard({ project: p, options }: { project: Project; options: AgentOption[] }) {
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2 font-mono text-body-lg">
          <FolderGit2 className="size-5 text-primary" aria-hidden="true" />
          <ProjectLink repo={p.repo} className="hover:underline" />
          {p.settings.jira ? <Badge tone="info">Jira {p.settings.jira.project}</Badge> : null}
        </CardTitle>
        <CardDescription className="flex items-center gap-1.5">
          {p.fork ? <GitFork className="size-3.5" aria-hidden="true" /> : null}
          {p.fork ? `Pushes to the fork ${p.fork}` : 'Pushes to the repository'}
        </CardDescription>
        <CountLine repo={p.repo} />
      </CardHeader>
      <CardContent className="flex flex-col pt-3">
        <ProjectSettingsSections project={p} options={options} />
      </CardContent>
    </Card>
  )
}

/** Every setting of the project file, in the file's sections. */
export function ProjectSettingsSections({
  project: p,
  options,
}: {
  project: Project
  options: AgentOption[]
}) {
  return (
    <>
      <Agent project={p} options={options} />
      <General project={p} />
      <Jira project={p} />
      <Intake project={p} />
      <Checks project={p} />
      <Review project={p} />
      <Workspace project={p} />
    </>
  )
}
