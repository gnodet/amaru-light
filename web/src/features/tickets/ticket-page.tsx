import { useQuery } from '@tanstack/react-query'
import {
  ExternalLink,
  FileSearch,
  GitBranch,
  GitPullRequest,
  Hand,
  Hourglass,
  ShieldAlert,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import type { ReactNode } from 'react'
import { DecisionBadge } from '@/components/app/decision-badge'
import { IssueTitle } from '@/components/app/issue-title'
import { Markdown } from '@/components/app/markdown'
import { ApiError } from '@/lib/api/client'
import { ticketQuery } from '@/lib/api/queries'
import { Callout, EmptyState, ErrorState, PageHeader } from '@/components/app/page'
import { StateBadge } from '@/components/app/state-badge'
import { Skeleton } from '@/components/ui/skeleton'
import { relative, stamp } from '@/lib/format'
import { useTimeZone } from '@/lib/time-zone'
import {
  awaitedMode,
  badgeLabel,
  failedBuild,
  goalNote,
  isDiscussion,
  isHeld,
  restText,
  reviewersText,
  slotText,
  stateLabel,
} from '@/lib/tickets'
import { TicketRunCard } from '@/features/workflows/ticket-run-card'
import { AdoptPanel } from './adopt-panel'
import { DescriptionPanel } from './description'
import { EffortBlock } from './effort-block'
import { FeedbackItem, FeedbackPanel } from './feedback-panel'
import { FollowUpsPanel } from './follow-ups-panel'
import { GuideForm } from './guide-form'
import { PendingPanel } from './pending-panel'
import { ReviewPanel } from './review-panel'
import { TicketActions } from './ticket-actions'
import { TicketDetails } from './ticket-details'
import { Timeline } from './timeline'
import { UsageLimits } from './usage-limits'

function ExternalLinkButton({ href, children }: { href: string; children: ReactNode }) {
  return (
    <Button
      variant="outline"
      size="sm"
      asChild
      className="h-7 gap-1.5 px-2.5 text-label [&_svg]:size-3.5"
    >
      <a href={href} target="_blank" rel="noopener noreferrer">
        {children}
        <ExternalLink className="text-muted-foreground" aria-hidden="true" />
      </a>
    </Button>
  )
}

function Loading() {
  return (
    <div className="flex flex-col gap-4" aria-label="Loading the ticket">
      <Skeleton className="h-4 w-40" />
      <Skeleton className="h-10 w-2/3" />
      <Skeleton className="h-5 w-56" />
      <div className="grid gap-6 lg:grid-cols-[1fr_22rem]">
        <Skeleton className="h-96" />
        <Skeleton className="h-72" />
      </div>
    </div>
  )
}

export function TicketPage({ id }: { id: number }) {
  const zone = useTimeZone()
  const query = useQuery(ticketQuery(id))
  const t = query.data

  if (query.isPending) return <Loading />
  if (!t) {
    const missing = query.error instanceof ApiError && query.error.status === 404
    return (
      <>
        <PageHeader
          title={`Ticket ${id}`}
          crumbs={[{ label: 'Tickets', to: '/' }, { label: `Ticket ${id}` }]}
        />
        {missing ? (
          <EmptyState icon={FileSearch} title={`There is no ticket ${id}`}>
            It may have been claimed in another daemon's database.
          </EmptyState>
        ) : (
          <ErrorState error={query.error} retry={() => void query.refetch()} />
        )}
      </>
    )
  }

  const awaited = awaitedMode(t)
  return (
    <>
      <PageHeader
        title={<IssueTitle title={t.title || '(untitled)'} />}
        documentTitle={`${t.reference} ${stateLabel(t.state)}`}
        crumbs={[{ label: 'Tickets', to: '/' }, { label: `Ticket ${t.id}` }]}
        description={
          <span className="flex flex-wrap items-center gap-2">
            <code className="font-mono text-code text-foreground">{t.reference}</code>
            <StateBadge state={t.state} waits={isHeld(t)} label={badgeLabel(t)} />
            {t.review_decision ? <DecisionBadge decision={t.review_decision} /> : null}
            {t.review_decision?.outdated ? (
              <span className="text-label">the approval is for an older commit</span>
            ) : null}
            {t.waits_for_slot ? (
              <span className="text-label">{slotText(t.waits_for_slot)}</span>
            ) : null}
            {goalNote(t.goal) ? <span className="text-label">{t.goal} only</span> : null}
            {isDiscussion(t) ? <span className="text-label">discussion</span> : null}
            <span className="text-label" title={stamp(t.updated_at, zone)}>
              updated {relative(t.updated_at)}
            </span>
          </span>
        }
        actions={<TicketActions ticket={t} />}
        stackActions
      >
        {t.issue_url || t.pr_url || t.branch_url ? (
          <div className="flex flex-wrap gap-2">
            {t.issue_url ? (
              <ExternalLinkButton href={t.issue_url}>
                {failedBuild(t)?.issue === null ? 'CI run' : 'Issue'}
              </ExternalLinkButton>
            ) : null}
            {t.pr_url ? (
              <ExternalLinkButton href={t.pr_url}>
                <GitPullRequest aria-hidden="true" />
                Pull request #{t.pr_number}
              </ExternalLinkButton>
            ) : null}
            {t.branch_url ? (
              <ExternalLinkButton href={t.branch_url}>
                <GitBranch aria-hidden="true" />
                Branch
              </ExternalLinkButton>
            ) : null}
          </div>
        ) : null}
      </PageHeader>

      {query.isError ? <ErrorState error={query.error} /> : null}

      {t.state === 'BLOCKED' && t.reason ? (
        <Callout tone="warning" icon={Hand} title="Blocked: the daemon needs you">
          <div className="mt-1 max-h-72 overflow-auto">
            <Markdown>{t.reason}</Markdown>
          </div>
        </Callout>
      ) : null}
      {awaited === null ? null : <AdoptPanel key={awaited} ticket={t} number={awaited} />}
      {t.waits_for_limit ? <UsageLimits limits={[t.waits_for_limit]} /> : null}
      {t.waits_after_error ? (
        <Callout tone="warning" icon={Hourglass} title={restText(t.waits_after_error, zone)}>
          <p>
            {t.waits_after_error.hears_reviewers
              ? 'Retry, guidance for the agent, or something new from a reviewer starts it now.'
              : 'Retry or guidance for the agent starts it now.'}{' '}
            The last error:
          </p>
          <pre className="mt-1 max-h-72 overflow-auto font-mono text-label whitespace-pre-wrap">
            {t.waits_after_error.error}
          </pre>
        </Callout>
      ) : null}
      {t.waits_for_reviewers ? (
        <Callout
          tone="info"
          icon={Hourglass}
          title={reviewersText({ ...t, waits_for_reviewers: t.waits_for_reviewers }, zone)}
        >
          {t.goal === 'review' ? (
            <p>
              The next round starts once the author of the pull request neither answered the review
              nor pushed for the quiet period, an hour after the first answer or push at the latest.
              A review requested from the bot starts it now.
            </p>
          ) : (
            <p>
              The review round starts once no reviewer wrote anything new for the quiet period, an
              hour after the first comment at the latest. A review that approves or asks for
              changes, a failed check or guidance for the agent starts it now.
            </p>
          )}
        </Callout>
      ) : null}
      {t.state === 'WAITING' && t.reason ? (
        <Callout tone="info" icon={Hourglass} title="Waiting: the daemon goes on by itself">
          <div className="mt-1 max-h-72 overflow-auto">
            <Markdown>{t.reason}</Markdown>
          </div>
        </Callout>
      ) : null}
      {t.guard_rejected && t.state === 'BLOCKED' ? (
        <Callout
          tone="destructive"
          icon={ShieldAlert}
          title="Stopped by the prompt-injection guard"
        >
          {t.guard_held ? (
            <div className="flex flex-col gap-3">
              <p>
                The agent has not seen this feedback. Unblock, or running the step again, gives it
                to the agent as it is; guidance takes its place.
              </p>
              <FeedbackItem f={t.guard_held} />
            </div>
          ) : (
            'Unblocking lets the text the guard stopped on through for this ticket.'
          )}
        </Callout>
      ) : null}

      <GuideForm key={t.id} ticket={t} />

      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_22rem]">
        <div className="flex min-w-0 flex-col gap-6">
          <DescriptionPanel body={t.body} />
          <ReviewPanel ticket={t} />
          <TicketRunCard ticket={t.id} waits={isHeld(t)} />
          <PendingPanel id={t.id} />
          {isDiscussion(t) ? null : <FeedbackPanel ticket={t} />}
          <FollowUpsPanel id={t.id} />
          <Timeline id={t.id} />
        </div>
        <div className="flex min-w-0 flex-col gap-6">
          <EffortBlock ticket={t} />
          <TicketDetails ticket={t} />
        </div>
      </div>
    </>
  )
}
