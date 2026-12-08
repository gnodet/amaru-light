import { useQuery, useQueryClient } from '@tanstack/react-query'
import { ArrowDown, ChevronRight, History } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { eventsQuery } from '@/lib/api/queries'
import type { TicketEvent } from '@/lib/api/types'
import { describe, type EventTone, type EventView } from '@/lib/events'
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
    <Collapsible className="group/detail inline">
      <CollapsibleTrigger className="inline-flex items-center align-middle text-muted-foreground/60 hover:text-muted-foreground">
        <ChevronRight className="size-3.5 transition-transform group-data-[state=open]/detail:rotate-90" />
      </CollapsibleTrigger>
      <CollapsibleContent>{pre}</CollapsibleContent>
    </Collapsible>
  )
}

export function EventRow({ event, view }: { event: TicketEvent; view: EventView }) {
  const v = view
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
  const [showTools, setShowTools] = useState(true)
  const [hasNew, setHasNew] = useState(false)
  const end = useRef<HTMLLIElement>(null)
  const bottomVisible = useRef(false)
  const seen = useRef<number | null>(null)
  const count = events.data?.length ?? 0

  const observerRef = useCallback((node: HTMLLIElement | null) => {
    if (!node) return
    const obs = new IntersectionObserver(
      ([entry]) => {
        bottomVisible.current = !!entry?.isIntersecting
        if (entry?.isIntersecting) setHasNew(false)
      },
      { threshold: 0.1 },
    )
    obs.observe(node)
    return () => obs.disconnect()
  }, [])

  useEffect(() => {
    if (!count || seen.current === null) {
      seen.current = count
      return
    }
    if (count > seen.current) {
      if (!bottomVisible.current) {
        setHasNew(true)
      } else {
        end.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
      }
    }
    seen.current = count
  }, [count])

  const scrollToBottom = () => {
    end.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
    setHasNew(false)
  }

  const all = (events.data ?? []).map((e) => ({ event: e, view: describe(e) }))
  const visible = showTools
    ? all
    : all.filter(({ view }) => view.tone !== 'tool' && view.tone !== 'quiet')

  return (
    <section aria-labelledby="timeline-title" className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-3">
        <h2 id="timeline-title" className="text-subheading">
          Timeline
        </h2>
        <div className="flex items-center gap-4">
          <Label className="text-label font-normal text-muted-foreground">
            <Switch checked={showTools} onCheckedChange={setShowTools} aria-label="Verbose" />
            Verbose
          </Label>
        </div>
      </div>
      <Card className="relative py-3">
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
            {visible.map(({ event, view }) => (
              <EventRow key={event.id} event={event} view={view} />
            ))}
            <li
              ref={(node) => {
                ;(end as React.MutableRefObject<HTMLLIElement | null>).current = node
                observerRef(node)
              }}
              aria-hidden="true"
            />
          </ol>
        )}
        {hasNew ? (
          <div className="sticky bottom-2 flex justify-center">
            <Button
              size="sm"
              variant="secondary"
              className="gap-1.5 opacity-80 shadow-md hover:opacity-100"
              onClick={scrollToBottom}
            >
              <ArrowDown className="size-3.5" />
              New events
            </Button>
          </div>
        ) : null}
      </Card>
    </section>
  )
}
