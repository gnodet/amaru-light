import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ChevronRight, FolderGit2, Hand } from 'lucide-react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { toast } from '@/components/ui/toast'
import { infoQuery, ticketCountsQuery, useDefaultAgent } from '@/lib/api/queries'
import type { AgentOption, CheckSettings, EffortSettings, Level, Project } from '@/lib/api/types'
import { optionLabel, optionSummary } from '@/lib/agents'
import { reactionLabel, spanLabel } from '@/lib/settings'
import { effortAgents, levelLabel, planLabel, type Phase } from '@/lib/effort'
import { countsToGroups, selfReviewLabel } from '@/lib/tickets'
import { AgentSelect } from '../agent-select'
import { AccessProblem } from './access-status'
import { jiraBadge } from '@/lib/access'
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

/** "3 in progress · 12 finished" and a badge for tickets that need you, from the daemon's counts. */
function ProjectStatus({ repo }: { repo: string }) {
  const { data: counts } = useQuery(ticketCountsQuery(repo))
  const { data: info } = useQuery(infoQuery)
  if (!counts) return <span className="text-label font-normal text-muted-foreground">…</span>
  const g = countsToGroups(counts.by_state, info?.states)
  const parts = [
    g.active ? `${g.active} in progress` : null,
    g.review ? `${g.review} awaiting review` : null,
    g.done ? `${g.done} finished` : null,
  ].filter(Boolean)
  return (
    <span className="flex flex-wrap items-center gap-2">
      <span className="text-label font-normal text-muted-foreground">
        {parts.length ? parts.join(' · ') : g.blocked ? null : 'No tickets yet'}
      </span>
      {g.blocked ? (
        <Badge tone="warning">
          <Hand aria-hidden="true" />
          {g.blocked} {g.blocked === 1 ? 'needs' : 'need'} you
        </Badge>
      ) : null}
    </span>
  )
}

/** The select of the agent new tickets of a project get, or its name when there is no choice. */
function AgentChoice({ project: p, options }: { project: Project; options: AgentOption[] }) {
  const choose = useDefaultAgent()
  if (options.length < 2) return <span>{optionLabel(options, p.agent)}</span>
  return (
    <AgentSelect
      options={options}
      project={{ repo: p.repo, ownAccountsOnly: p.own_accounts_only }}
      value={p.agent}
      label={`Fallback agent of ${p.repo}`}
      disabled={choose.isPending}
      onChange={(agent) =>
        choose.mutate(
          { repo: p.repo, agent },
          {
            onSuccess: (r) =>
              toast.success(`New tickets of ${p.repo} get ${optionLabel(options, r.agent)}`),
            onError: (e) => toast.error('Could not change the agent', errorText(e)),
          },
        )
      }
    />
  )
}

function SignInWarning({ project: p }: { project: Project }) {
  if (!p.waiting_for_sign_in.length) return null
  return (
    <Badge tone="warning">
      <Hand aria-hidden="true" />
      {p.waiting_for_sign_in.join(', ')} not signed in
    </Badge>
  )
}

/** The agent new tickets of a project get; tickets that started keep theirs. */
function DefaultAgent({ project: p, options }: { project: Project; options: AgentOption[] }) {
  const configured = p.configured_agent || p.agent
  const note =
    p.agent === configured
      ? 'From the project file. New tickets get it; each ticket can switch on its page.'
      : `Chosen here; the project file says ${optionLabel(options, configured)}. New tickets get it; tickets that started keep theirs.`
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-2">
        <div className="w-56">
          <AgentChoice project={p} options={options} />
        </div>
        <SignInWarning project={p} />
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
      <Setting name="Merged branches" yaml="delete_merged_branches">
        {s.delete_merged_branches ? 'Deleted once merged' : 'Kept'}
      </Setting>
      <Setting name="Tickets from" yaml="tickets_from">
        {s.jira ? (
          'Jira (below)'
        ) : s.tickets_from ? (
          <>
            Issues and pull requests of <Mono value={s.tickets_from} />;{' '}
            {s.tickets_work === 'implement' ? 'implements them here' : 'writes their tests here'}
          </>
        ) : (
          'GitHub issues of this repository'
        )}
      </Setting>
    </Section>
  )
}

/** How the last access check's Jira sign-in went: a token can be set and
 *  still fail. */
function JiraAccess({ project: p }: { project: Project }) {
  const badge = jiraBadge(p.access, p.jira_token_set)
  if (!badge) return null
  return (
    <Badge tone={badge.tone} title={badge.title}>
      {badge.label}
    </Badge>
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
          <JiraAccess project={p} />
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
      <Setting name="Review agent per level" yaml="effort.agents.review">
        <AgentList rows={phaseRows(p.effort, 'review')} />
      </Setting>
      <Setting name="Risky paths" yaml="effort.risk_paths">
        <Tags values={p.effort.risk_paths ?? []} />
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
      <Setting name="Offers unanswered comments again" yaml="review.resolve_threads">
        <YesNo value={r.resolve_threads} yes="Yes" no="No" />
      </Setting>
      <Setting name="Reaction" yaml="review.reaction">
        {reactionLabel(r.reaction)}
      </Setting>
      <Setting name="Re-requests review" yaml="review.rerequest">
        <YesNo value={r.rerequest} yes="Yes" no="No" />
      </Setting>
    </Section>
  )
}

/** One phase's agent rows, by level; the phase prefix is the section's title. */
function phaseRows(e: EffortSettings, phase: Phase): [Level, string][] {
  return effortAgents(e)
    .filter(([p]) => p === phase)
    .map(([, level, agent]) => [level, agent])
}

function AgentList({ rows }: { rows: [Level, string][] }) {
  if (!rows.length)
    return <span className="text-muted-foreground">The ticket's agent, at every level</span>
  return (
    <ul className="flex flex-col gap-1">
      {rows.map(([level, agent]) => (
        <li key={level} className="flex flex-wrap items-center gap-1.5">
          <span className="text-muted-foreground">{levelLabel(level)}</span>
          <Mono value={agent} />
        </li>
      ))}
    </ul>
  )
}

function Triage({ project: p }: { project: Project }) {
  const e = p.effort
  return (
    <Section title="Triage">
      <Setting name="Triage agent" yaml="effort.triage">
        <Mono value={e.triage} />
      </Setting>
      <Setting name="Default level" yaml="effort.default">
        {levelLabel(e.default)}
      </Setting>
      <Setting name="Ceiling" yaml="effort.max">
        {levelLabel(e.max)}
      </Setting>
    </Section>
  )
}

function Plan({ project: p }: { project: Project }) {
  return (
    <Section title="Plan">
      <Setting name="Plan phase" yaml="plan">
        {planLabel(p.plan)}
      </Setting>
      <Setting name="Plan agent per level" yaml="effort.agents.plan">
        <AgentList rows={phaseRows(p.effort, 'plan')} />
      </Setting>
    </Section>
  )
}

function Implementation({ project: p }: { project: Project }) {
  const e = p.effort
  return (
    <Section title="Implementation">
      <Setting name="Implement agent per level" yaml="effort.agents.implement">
        <AgentList rows={phaseRows(e, 'implement')} />
      </Setting>
      <Setting name="Escalates" yaml="effort.escalate">
        <YesNo
          value={e.escalate}
          yes="Raises a level when a ticket struggles"
          no="No: a stuck ticket blocks"
        />
      </Setting>
    </Section>
  )
}

function Workspace({ project: p }: { project: Project }) {
  const keep = p.settings.workspace.keep_blocked
  const clean = p.settings.workspace.clean
  return (
    <Section title="Workspace">
      <Setting name="Blocked worktrees" yaml="workspace.keep_blocked">
        {keep === 'forever' ? 'Kept until the ticket ends' : `Kept for ${spanLabel(keep)}`}
      </Setting>
      <Setting name="Build output" yaml="workspace.clean">
        {clean ? (
          <>
            <code className="font-mono text-code">{clean.run}</code>, after {spanLabel(clean.after)}{' '}
            untouched
          </>
        ) : (
          'Kept'
        )}
      </Setting>
    </Section>
  )
}

/** A project in the list: where its tickets come from and how they are doing. */
export function ProjectRow({ project: p }: { project: Project }) {
  const [owner = '', name = ''] = p.repo.split('/')
  const source = p.settings.jira
    ? `Jira ${p.settings.jira.project}`
    : p.settings.tickets_from
      ? `Issues of ${p.settings.tickets_from}`
      : null
  return (
    <li className="relative flex flex-col gap-3 border-b border-border px-5 py-4 last:border-b-0 md:flex-row md:items-center md:gap-6">
      <div className="flex min-w-0 flex-1 flex-col gap-1.5 pr-10 md:pr-0">
        <span className="flex min-w-0 flex-wrap items-center gap-2">
          <FolderGit2 className="size-4 shrink-0 text-primary" aria-hidden="true" />
          <ProjectLink repo={p.repo} className="truncate font-mono text-control hover:underline" />
          {source ? <Badge tone="info">{source}</Badge> : null}
        </span>
        <ProjectStatus repo={p.repo} />
        <SignInWarning project={p} />
        <AccessProblem report={p.access} />
      </div>
      <Link
        to="/projects/$owner/$name"
        params={{ owner, name }}
        aria-label={`Open ${p.repo}`}
        className="absolute top-4 right-3 flex size-8 items-center justify-center rounded-md text-muted-foreground hover:bg-secondary md:static md:shrink-0"
      >
        <ChevronRight className="size-4" aria-hidden="true" />
      </Link>
    </li>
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
      <Triage project={p} />
      <Plan project={p} />
      <Implementation project={p} />
      <Review project={p} />
      <Workspace project={p} />
    </>
  )
}
