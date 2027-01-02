import { useQuery } from '@tanstack/react-query'
import { GitPullRequest, Inbox, MessagesSquare, Plus, SearchX } from 'lucide-react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Pagination } from '@/components/app/pagination'
import { useShell } from '@/components/app/shell-context'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { hostsQuery, infoQuery, ticketCountsQuery, ticketPageQuery } from '@/lib/api/queries'
import {
  DEFAULT_PAGE_SIZE,
  PAGE_SIZES,
  shownFilters,
  ticketParams,
  type TicketFilters,
} from '@/lib/tickets'
import { FILTER_KEYS, TicketFilterBar } from './ticket-filters'
import { TicketsTable } from './tickets-table'

function TableSkeleton() {
  return (
    <div className="flex flex-col gap-4 p-5" aria-label="Loading tickets">
      {Array.from({ length: 6 }, (_, i) => (
        <div key={i} className="flex items-center gap-4">
          <Skeleton className="h-4 w-8" />
          <div className="flex flex-1 flex-col gap-2">
            <Skeleton className="h-4 w-2/3" />
            <Skeleton className="h-3 w-1/3" />
          </div>
          <Skeleton className="h-5 w-24" />
        </div>
      ))}
    </div>
  )
}

/**
 * One page of the tickets the filters find, as the daemon pages, searches and
 * sorts them. Changing a filter goes back to the first page.
 */
export function TicketList({
  filters,
  onFilters,
  fixedRepo = false,
  fixedGoal = false,
  reviews = false,
}: {
  filters: TicketFilters
  onFilters: (next: TicketFilters) => void
  fixedRepo?: boolean
  /** The list belongs to one goal (e.g. discussions): no goal filter, and its
   * own empty states. */
  fixedGoal?: boolean
  /** The Reviews tab: only reviews, with their columns. Otherwise the list
   * leaves reviews out unless a goal filter asks for them. */
  reviews?: boolean
}) {
  const { openClaim, openDiscussion } = useShell()
  const { data: info, isError: infoFailed } = useQuery(infoQuery)
  // Count in the project, of the kind, and among the reviews or the other
  // tickets, as the list is filtered, so the numbers match the rows.
  const shown = shownFilters(filters, reviews)
  const goals = { goal: reviews ? 'review' : undefined, not_goal: shown.not_goal }
  const { data: counts } = useQuery(ticketCountsQuery(filters.repo, filters.kind, goals))
  const page = useQuery({
    ...ticketPageQuery(ticketParams(shown, info?.states)),
    // A group needs the daemon's states: wait for them, or go by the states
    // this page knows when they cannot be loaded.
    enabled: !filters.group || info !== undefined || infoFailed,
  })
  const data = page.data
  // Only a page with a ticket on a remote host asks where the hosts are.
  const { data: hosts } = useQuery({
    ...hostsQuery,
    enabled: data?.tickets.some((t) => t.host) ?? false,
  })
  const filtered = FILTER_KEYS.some(
    (k) => filters[k] && !(fixedRepo && k === 'repo') && !(fixedGoal && k === 'kind'),
  )
  // The Discussions list keeps its kind when clearing the other filters.
  const cleared = {
    repo: fixedRepo ? filters.repo : undefined,
    kind: fixedGoal ? filters.kind : undefined,
  }

  return (
    <Card className="overflow-hidden">
      <TicketFilterBar
        filters={filters}
        info={info}
        infoFailed={infoFailed}
        fixedRepo={fixedRepo}
        fixedGoal={fixedGoal || reviews}
        waiting={counts?.waiting}
        waitingOthers={counts?.waiting_others}
        onChange={(next) => onFilters({ ...next, page: undefined })}
      />
      {!data && page.isError ? (
        <ErrorState error={page.error} retry={() => void page.refetch()} className="m-4" />
      ) : !data ? (
        <TableSkeleton />
      ) : !data.total && !filtered && fixedGoal ? (
        <EmptyState icon={MessagesSquare} title="No discussions yet">
          Start a conversation with the agent about a project topic.
          <div className="mt-4">
            <Button variant="primary" onClick={openDiscussion}>
              <Plus />
              Start discussion
            </Button>
          </div>
        </EmptyState>
      ) : !data.total && !filtered && reviews ? (
        <EmptyState icon={GitPullRequest} title="No reviews yet">
          Label a pull request for review, or claim one with Review in the claim dialog.
        </EmptyState>
      ) : !data.total && !filtered ? (
        <EmptyState icon={Inbox} title="No tickets yet">
          Claim an issue, or label one for the daemon to pick up.
          <div className="mt-4">
            <Button variant="primary" onClick={openClaim}>
              <Plus />
              Claim issue
            </Button>
          </div>
        </EmptyState>
      ) : !data.total ? (
        <EmptyState icon={SearchX} title="No tickets match">
          <Button variant="link" onClick={() => onFilters(cleared)}>
            Clear the filters
          </Button>
        </EmptyState>
      ) : (
        <div className={page.isPlaceholderData ? 'opacity-60 transition-opacity' : undefined}>
          <TicketsTable
            tickets={data.tickets}
            hosts={hosts}
            states={info?.states}
            reviews={reviews}
            sort={{ sort: filters.sort, dir: filters.dir }}
            onSort={(next) => onFilters({ ...filters, ...next, page: undefined })}
          />
        </div>
      )}
      {data && data.total ? (
        <Pagination
          page={data.page}
          perPage={data.per_page}
          total={data.total}
          sizes={PAGE_SIZES}
          busy={page.isPlaceholderData}
          onPage={(n) => onFilters({ ...filters, page: n > 1 ? n : undefined })}
          onPerPage={(n) =>
            onFilters({
              ...filters,
              page: undefined,
              per_page: n === DEFAULT_PAGE_SIZE ? undefined : n,
            })
          }
        />
      ) : null}
    </Card>
  )
}
