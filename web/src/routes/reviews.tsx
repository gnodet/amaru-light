import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { PageHeader } from '@/components/app/page'
import { TicketList } from '@/features/tickets/ticket-list'
import { searchOf, ticketSearch } from '@/lib/ticket-search'

export const Route = createFileRoute('/reviews')({
  validateSearch: ticketSearch,
  component: ReviewsRoute,
})

/** The reviews of pull requests, apart from the tickets: the same list, of the
 * review goal, with what each review did. */
function ReviewsRoute() {
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: '/reviews' })
  return (
    <>
      <PageHeader title="Reviews" description="Pull requests the daemon reviews, newest first." />
      <TicketList
        filters={filters}
        reviews
        onFilters={(next) =>
          void navigate({ search: searchOf(next), replace: next.page === filters.page })
        }
      />
    </>
  )
}
