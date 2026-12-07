import { useQuery, useQueryClient } from '@tanstack/react-query'
import { History } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { eventsQuery } from '@/lib/api/queries'
import type { TicketEvent } from '@/lib/api/types'
import { describe, type EventTone } from '@/lib/events'
import { clock, stamp } from '@/lib/format'
import { cn } from '@/lib/utils'

export const DOT: Record<EventTone, string> = {
  state: 'bg-primary ring-primary/20',
  operator: 'bg-accent-foreground ring-accent',
  agent: 'bg-info ring-info/20',
  tool: 'bg-muted-foreground/60 ring-muted',
  bad: 'bg-destructive ring-destructive/20',
  guard: 'bg-warning ring-warning/20',
  quiet: 'bg-border ring-transparent',
}

export const TEXT: Record<EventTone, string> = {
  state: 'text-control text-foreground',
  operator: 'text-control text-accent-foreground',
  agent: 'text-body-sm whitespace-pre-wrap text-foreground',
  tool: 'text-code text-muted-foreground',
  bad: 'text-control text-destructive',
  guard: 'text-control text-warning',
  quiet: 'text-body-sm text-muted-foreground',
}

export function Detail({ text, fold }: { text: string; fold?: boolean }) {
  const pre = (
    <pre className="mt-1.5 max-h-72 overflow-auto rounded-md border border-border bg-canvas p-2.5 text-code break-words whitespace-pre-wrap text-foreground">
      {text}
    </pre>
  )
  if (!fold) return pre
  return (
    <Collapsible className="mt-1">
      <CollapsibleTrigger asChild>
        <Button
          variant="link"
          size="sm"
          className="group h-auto gap-1 text-label text-muted-foreground no-underline hover:text-foreground"
        >
          <span className="group-data-[state=open]:hidden">Show full text</span>
          <span className="hidden group-data-[state=open]:inline">Hide full text</span>
        </Button>
      </CollapsibleTrigger>
      <CollapsibleContent>{pre}</CollapsibleContent>
    </Collapsible>
  )
}

export function EventRow({ event }: { event: TicketEvent }) {
  const v = describe(event)
  return (
    <li className="relative grid grid-cols-[4.5rem_1fr] gap-3 py-2 pr-4 sm:grid-cols-[5rem_1fr]">
      <time
        dateTime={event.at}
        title={stamp(event.at)}
        className="pt-0.5 text-right font-mono text-caption text-muted-foreground tabular-nums"
      >
        {clock(event.at)}
      </time>
      <div className="relative min-w-0 border-l border-border pl-5">
        <span
          aria-hidden="true"
          className={cn('absolute top-1.5 -left-[5px] size-2.5 rounded-full ring-4', DOT[v.tone])}
        />
        {v.tone === 'quiet' || v.tone === 'tool' ? (
          <span className="mr-2 text-caption tracking-wide text-muted-foreground uppercase">
            {v.kind}
          </span>
        ) : null}
        {v.text ? (
          <span className={cn('break-words', TEXT[v.tone], v.code && 'font-mono text-code')}>
            {v.text}
          </span>
        ) : null}
        {v.detail ? <Detail text={v.detail} fold={v.fold} /> : null}
      </div>
    </li>
  )
}

/** The ticket's event log, fetched a piece at a time. */
export function Timeline({ id }: { id: number }) {
  const client = useQueryClient()
  const events = useQuery(eventsQuery(client, id))
  const [follow, setFollow] = useState(true)
  const end = useRef<HTMLLIElement>(null)
  const count = events.data?.length ?? 0

  // Only events that arrive while the page is open scroll it; opening the
  // page or turning follow on does not jump to the end.
  const seen = useRef<number | null>(null)
  useEffect(() => {
    if (!count) return
    if (follow && seen.current !== null && count > seen.current) {
      end.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
    }
    seen.current = count
  }, [follow, count])

  return (
    <section aria-labelledby="timeline-title" className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-3">
        <h2 id="timeline-title" className="text-subheading">
          Timeline
        </h2>
        <Label className="text-label font-normal text-muted-foreground">
          <Switch checked={follow} onCheckedChange={setFollow} aria-label="Follow new events" />
          Follow new events
        </Label>
      </div>
      <Card className="py-3">
        {events.isPending ? (
          <div className="flex flex-col gap-3 px-5 py-2">
            {Array.from({ length: 5 }, (_, i) => (
              <Skeleton key={i} className="h-4" />
            ))}
          </div>
        ) : events.isError && !events.data ? (
          <ErrorState error={events.error} retry={() => void events.refetch()} className="mx-4" />
        ) : !count ? (
          <EmptyState icon={History} title="No events yet" />
        ) : (
          <ol aria-live="polite" aria-relevant="additions">
            {events.data?.map((e) => (
              <EventRow key={e.id} event={e} />
            ))}
            <li ref={end} aria-hidden="true" />
          </ol>
        )}
      </Card>
    </section>
  )
}
