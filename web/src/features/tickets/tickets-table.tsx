import {
  createColumnHelper,
  flexRender,
  functionalUpdate,
  rowSortingFeature,
  tableFeatures,
  useTable,
  type SortingState,
} from '@tanstack/react-table'
import { useMemo } from 'react'
import { ArrowDown, ArrowUp, ArrowUpDown, GitPullRequest } from 'lucide-react'
import { DecisionBadge } from '@/components/app/decision-badge'
import { IssueTitle } from '@/components/app/issue-title'
import { StateBadge } from '@/components/app/state-badge'
import { Button } from '@/components/ui/button'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import type { HostView, StateInfo, Ticket } from '@/lib/api/types'
import { firstLine, relative, stamp } from '@/lib/format'
import { hostProblem, ticketHost } from '@/lib/hosts'
import {
  badgeLabel,
  goalNote,
  isDiscussion,
  isFinished,
  isHeld,
  limitText,
  restText,
  reviewersText,
  slotText,
  type SortKey,
} from '@/lib/tickets'
import { authorText, lastRound, startedText, verdictText } from '@/lib/reviews'
import { useTimeZone } from '@/lib/time-zone'
import { cn } from '@/lib/utils'
import { TicketLink } from './ticket-link'

// The daemon sorts and pages the tickets; the table only shows the order.
const features = tableFeatures({ rowSortingFeature })

/** The daemon's sort key of each sortable column. */
const SORT_OF: Record<string, SortKey> = {
  id: 'id',
  title: 'title',
  state: 'state',
  updated_at: 'updated',
}
const COLUMN_OF = Object.fromEntries(Object.entries(SORT_OF).map(([c, k]) => [k, c]))

const column = createColumnHelper<typeof features, Ticket>()

/** Until when a ticket waits for usage or for reviewers, or rests after an error. */
function WaitsUntil({ ticket: t }: { ticket: Ticket }) {
  const zone = useTimeZone()
  return (
    <>
      {t.waits_for_limit ? (
        <span className="line-clamp-1 text-label font-normal text-muted-foreground">
          Waiting: {limitText(t.waits_for_limit, zone)}
        </span>
      ) : null}
      {t.waits_after_error ? (
        <span className="line-clamp-1 text-label font-normal text-muted-foreground">
          {restText(t.waits_after_error, zone)}
        </span>
      ) : null}
      {t.waits_for_reviewers ? (
        <span className="line-clamp-1 text-label font-normal text-muted-foreground">
          {reviewersText({ ...t, waits_for_reviewers: t.waits_for_reviewers }, zone)}
        </span>
      ) : null}
    </>
  )
}

function Updated({ at }: { at: string }) {
  const zone = useTimeZone()
  return (
    <time
      dateTime={at}
      title={stamp(at, zone)}
      className="text-label font-normal whitespace-nowrap text-muted-foreground"
    >
      {relative(at)}
    </time>
  )
}

/** What the rows need besides the ticket: the hosts, `undefined` while they load. */
interface RowContext {
  hosts?: HostView[]
  states?: StateInfo[]
}

/** The whole caption in a tooltip when the host is lost: a narrow row cuts its end off first. */
function captionTitle(t: Ticket, context: RowContext): string | undefined {
  const host = ticketHost(t, context.hosts)
  const problem = hostProblem(host)
  return host && problem ? `Runs on host ${host.name}, ${problem}` : undefined
}

/** " · on build-mac", and " · host offline" in the warning colour while the ticket runs. */
function HostCaption({ ticket: t, context }: { ticket: Ticket; context: RowContext }) {
  const host = ticketHost(t, context.hosts)
  if (!host) return null
  return (
    <>
      {` · on ${host.name}`}
      {hostProblem(host) ? (
        <span className={isFinished(t.state, context.states) ? undefined : 'text-warning'}>
          {` · host ${host.status === 'offline' ? 'offline' : 'unknown'}`}
        </span>
      ) : null}
    </>
  )
}

const makeColumns = (context: RowContext) =>
  column.columns([
    column.accessor('id', {
      header: '#',
      cell: (c) => (
        <span className="font-mono text-label text-muted-foreground">{c.getValue()}</span>
      ),
    }),
    column.accessor('title', {
      header: 'Issue',
      cell: ({ row: { original: t } }) => (
        <div className="flex min-w-0 flex-col gap-0.5">
          <TicketLink
            id={t.id}
            body={t.body}
            className="truncate text-control text-foreground after:absolute after:inset-0 hover:text-primary focus-visible:outline-none"
          >
            <IssueTitle title={t.title || '(untitled)'} />
          </TicketLink>
          <span
            title={captionTitle(t, context)}
            className="truncate font-mono text-caption text-muted-foreground"
          >
            {t.reference}
            {t.agent ? ` · ${t.agent}` : ''}
            {goalNote(t.goal) ? ` · ${t.goal}` : ''}
            {isDiscussion(t) ? ' · discussion' : ''}
            <HostCaption ticket={t} context={context} />
          </span>
          <span className="mt-1 flex flex-wrap gap-1 sm:hidden">
            <StateBadge state={t.state} waits={isHeld(t)} label={badgeLabel(t)} />
            {t.review_decision ? <DecisionBadge decision={t.review_decision} /> : null}
          </span>
          {t.state === 'BLOCKED' && t.reason ? (
            <span className="line-clamp-1 text-label font-normal text-warning">
              {firstLine(t.reason)}
            </span>
          ) : null}
          <WaitsUntil ticket={t} />
          {t.waits_for_slot ? (
            <span className="line-clamp-1 text-label font-normal text-muted-foreground">
              {slotText(t.waits_for_slot)}
            </span>
          ) : null}
          {t.state === 'WAITING' && t.reason ? (
            <span className="line-clamp-1 text-label font-normal text-muted-foreground">
              {firstLine(t.reason)}
            </span>
          ) : null}
        </div>
      ),
    }),
    column.accessor('state', {
      header: 'State',
      cell: ({ row: { original: t } }) => (
        <span className="flex flex-col items-start gap-1">
          <StateBadge state={t.state} waits={isHeld(t)} label={badgeLabel(t)} />
          {t.review_decision ? <DecisionBadge decision={t.review_decision} /> : null}
        </span>
      ),
    }),
    column.accessor('pr_number', {
      header: 'PR',
      enableSorting: false,
      cell: ({ row: { original: t } }) =>
        t.pr_number && t.pr_url ? (
          <a
            href={t.pr_url}
            target="_blank"
            rel="noopener noreferrer"
            className="relative z-10 inline-flex items-center gap-1 font-mono text-label text-primary hover:underline"
          >
            <GitPullRequest className="size-3.5" aria-hidden="true" />#{t.pr_number}
          </a>
        ) : (
          <span className="text-muted-foreground">—</span>
        ),
    }),
    column.accessor('updated_at', {
      header: 'Updated',
      cell: (c) => <Updated at={c.getValue()} />,
    }),
  ])

/** What the Reviews tab shows besides: who opened the pull request, the round,
 * the last verdict and how the review started. */
const reviewOnly = column.columns([
  column.display({
    id: 'author',
    header: 'Author',
    cell: ({ row: { original: t } }) => (
      <span className="truncate font-mono text-label">{authorText(t)}</span>
    ),
  }),
  column.display({
    id: 'round',
    header: 'Round',
    cell: ({ row: { original: t } }) => (
      <span className="font-mono text-label">{lastRound(t)?.round ?? '—'}</span>
    ),
  }),
  column.display({
    id: 'verdict',
    header: 'Last verdict',
    cell: ({ row: { original: t } }) => {
      const last = lastRound(t)
      return (
        <span className="text-label text-muted-foreground">
          {last ? verdictText(last.verdict) : 'None yet'}
        </span>
      )
    },
  }),
  column.display({
    id: 'started',
    header: 'Started',
    cell: ({ row: { original: t } }) => (
      <span className="text-label text-muted-foreground">{startedText(t.origin)}</span>
    ),
  }),
])

/** The columns of the Reviews tab, from those of every ticket: the ticket, then
 * what its review did. */
const makeReviewColumns = (columns: ReturnType<typeof makeColumns>) =>
  column.columns([columns[0], columns[1], ...reviewOnly, columns[2], columns[3]])

const WIDTH: Record<string, string> = {
  author: 'w-32 hidden lg:table-cell',
  round: 'w-16 hidden sm:table-cell',
  verdict: 'w-36 hidden md:table-cell',
  started: 'w-32 hidden lg:table-cell',
  id: 'w-14',
  title: 'max-w-0 w-full',
  state: 'w-40 hidden sm:table-cell',
  pr_number: 'w-20 hidden sm:table-cell',
  updated_at: 'w-28 text-right hidden md:table-cell',
}

export interface TicketSort {
  sort?: SortKey
  dir?: 'asc' | 'desc'
}

export function TicketsTable({
  tickets,
  sort,
  onSort,
  hosts,
  states,
  reviews = false,
}: {
  tickets: Ticket[]
  sort: TicketSort
  onSort: (next: TicketSort) => void
  /** `GET /api/hosts`; only asked for when a ticket on the page has a host. */
  hosts?: HostView[]
  states?: StateInfo[]
  /** The Reviews tab's columns. */
  reviews?: boolean
}) {
  const columns = useMemo(() => {
    const all = makeColumns({ hosts, states })
    return reviews ? makeReviewColumns(all) : all
  }, [hosts, states, reviews])
  const sortedColumn = sort.sort ? COLUMN_OF[sort.sort] : undefined
  const sorting: SortingState = sortedColumn ? [{ id: sortedColumn, desc: sort.dir !== 'asc' }] : []
  const table = useTable({
    features,
    columns,
    data: tickets,
    getRowId: (t) => String(t.id),
    manualSorting: true,
    sortDescFirst: true,
    state: { sorting },
    onSortingChange: (updater) => {
      const [first] = functionalUpdate(updater, sorting)
      const key = first ? SORT_OF[first.id] : undefined
      onSort(key && first ? { sort: key, dir: first.desc ? 'desc' : 'asc' } : {})
    },
  })

  return (
    <Table>
      <TableHeader>
        {table.getHeaderGroups().map((group) => (
          <TableRow key={group.id} className="hover:bg-transparent">
            {group.headers.map((header) => {
              const sorted = header.column.getIsSorted()
              const Icon = sorted === 'asc' ? ArrowUp : sorted === 'desc' ? ArrowDown : ArrowUpDown
              return (
                <TableHead
                  key={header.id}
                  className={WIDTH[header.column.id]}
                  aria-sort={
                    sorted === 'asc' ? 'ascending' : sorted === 'desc' ? 'descending' : undefined
                  }
                >
                  {header.column.getCanSort() ? (
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={header.column.getToggleSortingHandler()}
                      className={cn(
                        '-ml-2 h-7 gap-1 px-2 text-label text-muted-foreground hover:text-foreground',
                        sorted && 'text-foreground',
                      )}
                    >
                      {flexRender(header.column.columnDef.header, header.getContext())}
                      <Icon className={cn('size-3', !sorted && 'opacity-40')} aria-hidden="true" />
                    </Button>
                  ) : (
                    flexRender(header.column.columnDef.header, header.getContext())
                  )}
                </TableHead>
              )
            })}
          </TableRow>
        ))}
      </TableHeader>
      <TableBody>
        {table.getRowModel().rows.map((row) => (
          // The title link stretches over the row, so the whole row opens the ticket.
          <TableRow key={row.id} className="relative cursor-pointer">
            {row.getAllCells().map((cell) => (
              <TableCell key={cell.id} className={WIDTH[cell.column.id]}>
                {flexRender(cell.column.columnDef.cell, cell.getContext())}
              </TableCell>
            ))}
          </TableRow>
        ))}
      </TableBody>
    </Table>
  )
}
