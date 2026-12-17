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
import { Markdown } from '@/components/app/markdown'
import { ApiError } from '@/lib/api/client'
import { ticketQuery } from '@/lib/api/queries'
import { Callout, EmptyState, ErrorState, PageHeader } from '@/components/app/page'
import { StateBadge } from '@/components/app/state-badge'
import { Skeleton } from '@/components/ui/skeleton'
import { relative, stamp } from '@/lib/format'
import { isDiscussion, stateLabel } from '@/lib/tickets'
import { TicketRunCard } from '@/features/workflows/ticket-run-card'
import { EffortBlock } from './effort-block'
import { FeedbackPanel } from './feedback-panel'
import { GuideForm } from './guide-form'
import { PendingPanel } from './pending-panel'
import { TicketActions } from './ticket-actions'
import { TicketDetails } from './ticket-details'
import { Timeline } from './timeline'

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

  return (
    <>
      <PageHeader
        title={t.title || '(untitled)'}
        documentTitle={`${t.reference} ${stateLabel(t.state)}`}
        crumbs={[{ label: 'Tickets', to: '/' }, { label: `Ticket ${t.id}` }]}
        description={
          <span className="flex flex-wrap items-center gap-2">
            <code className="font-mono text-code text-foreground">{t.reference}</code>
            <StateBadge state={t.state} />
            {t.goal === 'analyze' ? <span className="text-label">analyze only</span> : null}
            {isDiscussion(t) ? <span className="text-label">discussion</span> : null}
            <span className="text-label" title={stamp(t.updated_at)}>
              updated {relative(t.updated_at)}
            </span>
          </span>
        }
        actions={<TicketActions ticket={t} />}
        stackActions
      >
        {t.issue_url || t.pr_url || t.branch_url ? (
          <div className="flex flex-wrap gap-2">
            {t.issue_url ? <ExternalLinkButton href={t.issue_url}>Issue</ExternalLinkButton> : null}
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
          Unblocking lets the text the guard stopped on through for this ticket.
        </Callout>
      ) : null}

      <GuideForm key={t.id} ticket={t} />

      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_22rem]">
        <div className="flex min-w-0 flex-col gap-6">
          <TicketRunCard ticket={t.id} />
          <PendingPanel id={t.id} />
          {isDiscussion(t) ? null : <FeedbackPanel ticket={t} />}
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
