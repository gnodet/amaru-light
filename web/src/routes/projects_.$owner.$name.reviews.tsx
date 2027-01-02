import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { TicketList } from '@/features/tickets/ticket-list'
import { searchOf, ticketSearch } from '@/lib/ticket-search'

export const Route = createFileRoute('/projects_/$owner/$name/reviews')({
  validateSearch: ticketSearch,
  component: ProjectReviewsRoute,
})

/** The project's reviews of pull requests, as the Reviews page lists them. */
function ProjectReviewsRoute() {
  const { owner, name } = Route.useParams()
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: '/projects/$owner/$name/reviews' })
  return (
    <TicketList
      filters={{ ...filters, repo: `${owner}/${name}` }}
      fixedRepo
      reviews
      onFilters={({ repo: _repo, ...next }) =>
        void navigate({ search: searchOf(next), replace: next.page === filters.page })
      }
    />
  )
}
