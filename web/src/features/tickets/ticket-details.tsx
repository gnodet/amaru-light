import { useQuery } from '@tanstack/react-query'
import { CircleHelp, WifiOff } from 'lucide-react'
import type { ReactNode } from 'react'
import { Markdown } from '@/components/app/markdown'
import { Badge } from '@/components/ui/badge'
import { Card } from '@/components/ui/card'
import { hostsQuery, infoQuery, ticketCostsQuery } from '@/lib/api/queries'
import type { Goal, Ticket } from '@/lib/api/types'
import { duration, stamp, tokens, usd } from '@/lib/format'
import { githubUrl } from '@/lib/github'
import { forkFlow } from '@/lib/promotion'
import { hostProblem, hostProblemTone, ticketHost } from '@/lib/hosts'
import { useTimeZone } from '@/lib/time-zone'
import {
  failedBuild,
  isDiscussion,
  isFinished,
  projectOf,
  roundsText,
  stateLabel,
} from '@/lib/tickets'

function Fact({ name, children }: { name: string; children: ReactNode }) {
  if (children === null || children === undefined || children === '' || children === false) {
    return null
  }
  return (
    <div className="grid grid-cols-[7.5rem_1fr] gap-3 py-2 text-body-sm">
      <dt className="text-label text-muted-foreground">{name}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </div>
  )
}

const code = (value: string | null) =>
  value ? <code className="font-mono text-code break-all">{value}</code> : null

const GOAL: Record<Goal, string> = {
  implement: 'Implement',
  analyze: 'Analyze and comment',
  review: 'Review the pull request',
  backport: 'Backport the pull request',
}

const ORIGIN = {
  manual: 'Claimed by hand',
  milestone: 'From a milestone',
  autonomous: 'Picked up by label',
  adopted: 'Adopted pull request',
} as const

/** Where fork-first work is: each place a link once it exists, else what makes it. */
function ForkFlow({ ticket, web }: { ticket: Ticket; web: string }) {
  const flow = forkFlow(ticket, web)
  if (!flow) return null
  return (
    <>
      <h2 id="fork-flow-title" className="text-subheading">
        Fork → upstream
      </h2>
      <Card className="px-5 py-2">
        <dl aria-labelledby="fork-flow-title" className="divide-y divide-border">
          {flow.map((item) => (
            <Fact key={item.name} name={item.name}>
              {item.url ? (
                <a
                  href={item.url}
                  target="_blank"
                  rel="noreferrer"
                  className="font-mono text-code break-all text-primary hover:underline"
                >
                  {item.label}
                </a>
              ) : item.label ? (
                <code className="font-mono text-code break-all">{item.label}</code>
              ) : (
                <span className="text-muted-foreground">{item.pending}</span>
              )}
            </Fact>
          ))}
        </dl>
      </Card>
    </>
  )
}

export function TicketDetails({ ticket: t }: { ticket: Ticket }) {
  const zone = useTimeZone()
  const { data: info } = useQuery(infoQuery)
  const project = projectOf(info?.projects, t.repo)
  return (
    <section aria-labelledby="details-title" className="flex flex-col gap-3">
      <ForkFlow ticket={t} web={githubUrl(info?.daemon.github_host)} />
      <h2 id="details-title" className={forkFlow(t) ? 'mt-3 text-subheading' : 'text-subheading'}>
        Details
      </h2>
      <Card className="px-5 py-2">
        <dl className="divide-y divide-border">
          <Fact name="Repository">{code(t.repo)}</Fact>
          {/* A discussion's branch is a local, never-pushed checkout; it is not
              part of what the operator tracks, so the row is hidden. */}
          <Fact name="Branch">{isDiscussion(t) ? null : code(t.branch)}</Fact>
          <Fact name="Base">{isDiscussion(t) ? null : code(t.base)}</Fact>
          <Fact name="Stacked on">
            {t.stacked_on.length ? t.stacked_on.map((n) => `#${n}`).join(', ') : null}
          </Fact>
          <Fact name="Agent">{t.agent}</Fact>
          <Fact name="Host">{t.host ? <HostFact ticket={t} /> : null}</Fact>
          <Fact name="Goal">{isDiscussion(t) ? 'Discussion' : GOAL[t.goal]}</Fact>
          <Fact name="Origin">
            {failedBuild(t) ? 'Picked up from a failed build' : (ORIGIN[t.origin] ?? t.origin)}
          </Fact>
          {/* Fix and review rounds do not apply to a discussion. */}
          <Fact name="Fix rounds">
            {isDiscussion(t) ? null : roundsText(t.fix_rounds, project?.max_fix_rounds)}
          </Fact>
          <Fact name="Review rounds">
            {isDiscussion(t) ? null : roundsText(t.review_rounds, project?.review.max_rounds)}
          </Fact>
          <Fact name="Blocked from">
            {t.state === 'BLOCKED' && t.blocked_from ? stateLabel(t.blocked_from) : null}
          </Fact>
          <Fact name="Self-reviewed">{t.self_reviewed ? 'Yes' : null}</Fact>
          <Fact name="Complete">
            {t.complete ? 'The agent says every requirement is met' : null}
          </Fact>
          <Fact name="Checks skipped">
            {t.checks_skipped_by ? `By the ${t.checks_skipped_by}` : null}
          </Fact>
          <Fact name="Labels">{t.labels.length ? t.labels.join(', ') : null}</Fact>
          <Fact name="Worktree">{code(t.worktree)}</Fact>
          <Fact name="Agent session">{code(t.session_id)}</Fact>
          <Fact name="Created">{stamp(t.created_at, zone)}</Fact>
          <Fact name="Updated">{stamp(t.updated_at, zone)}</Fact>
        </dl>
      </Card>
      {t.summary ? (
        <>
          <h2 className="mt-3 text-subheading">Agent summary</h2>
          <Card className="p-5">
            <Markdown>{t.summary}</Markdown>
          </Card>
        </>
      ) : null}
      <TicketCostSection id={t.id} />
    </section>
  )
}

/** The remote host's name, its platform while online, and a badge when it is lost. */
function HostFact({ ticket: t }: { ticket: Ticket }) {
  const { data: info } = useQuery(infoQuery)
  const { data: hosts } = useQuery(hostsQuery)
  const host = ticketHost(t, hosts)
  if (!host) return null
  const problem = hostProblem(host)
  const Icon = host.status === 'offline' ? WifiOff : CircleHelp
  return (
    <span className="flex flex-wrap items-center gap-2">
      {code(host.name)}
      {host.status === 'online' && host.platform ? (
        <span className="text-muted-foreground">{host.platform}</span>
      ) : null}
      {problem ? (
        <Badge
          tone={hostProblemTone(isFinished(t.state, info?.states))}
          className="whitespace-normal"
        >
          <Icon aria-hidden="true" />
          {problem}
        </Badge>
      ) : null}
    </span>
  )
}

function TicketCostSection({ id }: { id: number }) {
  const { data } = useQuery(ticketCostsQuery(id))
  if (!data || data.summary.session_count === 0) return null
  const s = data.summary
  return (
    <>
      <h2 className="mt-3 text-subheading">Cost</h2>
      <Card className="px-5 py-2">
        <dl className="divide-y divide-border">
          <Fact name="Total cost">{usd(s.total_cost_usd)}</Fact>
          <Fact name="Sessions">{s.session_count}</Fact>
          <Fact name="Input tokens">{tokens(s.total_input_tokens)}</Fact>
          <Fact name="Output tokens">{tokens(s.total_output_tokens)}</Fact>
          {s.total_cache_tokens > 0 ? (
            <Fact name="Cache tokens">{tokens(s.total_cache_tokens)}</Fact>
          ) : null}
          <Fact name="Turns">{s.total_turns || null}</Fact>
          <Fact name="Duration">{duration(s.total_duration_secs)}</Fact>
        </dl>
      </Card>
    </>
  )
}
