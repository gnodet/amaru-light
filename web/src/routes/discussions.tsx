import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { PageHeader } from '@/components/app/page'
import { TicketList } from '@/features/tickets/ticket-list'
import { searchOf, ticketSearch } from '@/lib/ticket-search'
import type { TicketFilters } from '@/lib/tickets'

/** The ticket list, pre-filtered to discussions by their kind. */
function discussionSearch(search: Record<string, unknown>): TicketFilters {
  return { ...ticketSearch(search), kind: 'discussion' }
}

export const Route = createFileRoute('/discussions')({
  validateSearch: discussionSearch,
  component: DiscussionsRoute,
})

function DiscussionsRoute() {
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: '/discussions' })
  return (
    <>
      <PageHeader title="Discussions" description="Conversations with the agent, newest first." />
      <TicketList
        filters={filters}
        fixedGoal
        onFilters={(next) =>
          // Keep the page pinned to discussions whatever the filter bar changes.
          void navigate({
            search: searchOf({ ...next, kind: 'discussion' }),
            replace: next.page === filters.page,
          })
        }
      />
    </>
  )
}
