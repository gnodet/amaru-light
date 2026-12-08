import { useInfiniteQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { LoaderCircle } from 'lucide-react'
import { ErrorState } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { Detail, DOT, TEXT } from '@/features/tickets/timeline'
import { projectEventsQuery } from '@/lib/api/queries'
import type { ProjectEvent } from '@/lib/api/types'
import { describe } from '@/lib/events'
import { relative, stamp } from '@/lib/format'
import { cn } from '@/lib/utils'

function ActivityRow({ event }: { event: ProjectEvent }) {
  const v = describe(event)
  return (
    <li className="relative border-l border-border py-2 pl-5">
      <span
        aria-hidden="true"
        className={cn('absolute top-3.5 -left-[5px] size-2.5 rounded-full ring-4', DOT[v.tone])}
      />
      <div className="flex flex-wrap items-baseline gap-x-2 text-label text-muted-foreground">
        <time dateTime={event.at} title={stamp(event.at)}>
          {relative(event.at)}
        </time>
        <Link
          to="/tickets/$id"
          params={{ id: event.ticket_id }}
          className="truncate font-mono text-primary hover:underline"
          title={event.title}
        >
          {event.reference}
        </Link>
        <span className="min-w-0 truncate">{event.title}</span>
      </div>
      <div className="min-w-0">
        {v.tone === 'quiet' || v.tone === 'tool' ? (
          <span className="mr-2 text-caption tracking-wide text-muted-foreground uppercase">
            {v.kind}
          </span>
        ) : null}
        {v.text ? (
          <span
            className={cn(
              'line-clamp-3 break-words',
              TEXT[v.tone],
              v.code && 'font-mono text-code',
            )}
          >
            {v.text}
          </span>
        ) : null}
        {v.detail ? <Detail text={v.detail} fold /> : null}
      </div>
    </li>
  )
}

/** The project's events, newest first; with `limit`, only the latest few. */
export function ActivityList({ repo, limit }: { repo: string; limit?: number }) {
  const query = useInfiniteQuery(projectEventsQuery(repo))
  const all = query.data?.pages.flatMap((p) => p.events) ?? []
  const events = limit ? all.slice(0, limit) : all
  return (
    <>
      {query.isPending ? (
        <Skeleton className="h-48" />
      ) : query.isError && !events.length ? (
        <ErrorState error={query.error} retry={() => void query.refetch()} />
      ) : !events.length ? (
        <p className="text-body-sm text-muted-foreground">Nothing has happened yet.</p>
      ) : (
        <div className="flex flex-col gap-3">
          <ol className="ml-1.5 max-h-[40rem] overflow-y-auto pr-1">
            {events.map((e) => (
              <ActivityRow key={e.id} event={e} />
            ))}
          </ol>
          {!limit && query.hasNextPage ? (
            <Button
              size="sm"
              className="self-start"
              disabled={query.isFetchingNextPage}
              onClick={() => void query.fetchNextPage()}
            >
              {query.isFetchingNextPage ? <LoaderCircle className="animate-spin" /> : null}
              Load older events
            </Button>
          ) : null}
        </div>
      )}
    </>
  )
}
