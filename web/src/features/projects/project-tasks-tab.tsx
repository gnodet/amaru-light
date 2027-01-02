import { useQuery } from '@tanstack/react-query'
import { GroupCounters } from '@/features/tickets/group-counters'
import { TicketList } from '@/features/tickets/ticket-list'
import { ticketCountsQuery } from '@/lib/api/queries'
import { countsToGroups, type TicketFilters } from '@/lib/tickets'
import { useProject } from './project-context'

/** The project's tickets: counters that filter, and the paged, searchable list. */
export function ProjectTasksTab({
  filters,
  onFilters,
}: {
  filters: TicketFilters
  onFilters: (next: TicketFilters) => void
}) {
  const { project, info } = useProject()
  const counts = useQuery(ticketCountsQuery(project.repo, undefined, { not_goal: 'review' }))
  return (
    <>
      <GroupCounters
        counts={counts.data ? countsToGroups(counts.data.by_state, info.states) : null}
        selected={filters.group}
        onSelect={(group) => onFilters({ ...filters, group, state: undefined, page: undefined })}
      />
      <TicketList filters={filters} onFilters={onFilters} fixedRepo />
    </>
  )
}
