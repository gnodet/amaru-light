// The notification center: a bell with the unread count, and a panel of what
// needs attention, what failed and what finished.

import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Bell, BellOff, CheckCheck, CircleCheck, WifiOff } from 'lucide-react'
import { useEffect, useId, useRef, useState, useSyncExternalStore } from 'react'
import { Button } from '@/components/ui/button'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetTitle,
  SheetTrigger,
} from '@/components/ui/sheet'
import { Skeleton } from '@/components/ui/skeleton'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { daemonUp } from '@/lib/api/client'
import {
  cronJobsQuery,
  infoQuery,
  newestNotification,
  notificationsQuery,
  useReadAllNotifications,
  useReadNotification,
  useUnreadCount,
} from '@/lib/api/queries'
import type { Notification, NotificationFilter } from '@/lib/api/types'
import { relative, stamp } from '@/lib/format'
import {
  badgeText,
  bellLabel,
  entityLabel,
  FILTERS,
  newAlerts,
  notificationTarget,
  SEVERITY,
  type Known,
} from '@/lib/notifications'
import { useMediaQuery } from '@/lib/use-media-query'
import { cn } from '@/lib/utils'
import { EmptyState, ErrorState, errorText } from './page'

/** From here up the panel drops down from the bell; below, it is a sheet. */
const WIDE = '(min-width: 40rem)'

/**
 * Tells screen reader users once of each new notification that waits for
 * them; the count itself is only in the bell's name, read when it is focused.
 */
function useAnnouncement(): string {
  const { data } = useInfiniteQuery(notificationsQuery('all'))
  const seen = useRef<Set<string> | undefined>(undefined)
  const [text, setText] = useState('')
  const newest = data?.pages[0]?.notifications
  useEffect(() => {
    if (!newest) return
    const { seen: next, fresh } = newAlerts(seen.current, newest)
    seen.current = next
    if (fresh.length === 1 && fresh[0]) setText(`Action required: ${fresh[0].title}`)
    else if (fresh.length > 1) setText(`${fresh.length} new notifications require action`)
  }, [newest])
  return text
}

/** The bell of the top bar, and of the full-screen pages' headers. */
export function NotificationBell({ className }: { className?: string }) {
  const [open, setOpen] = useState(false)
  const wide = useMediaQuery(WIDE)
  const unread = useUnreadCount()
  const announcement = useAnnouncement()
  const titleId = useId()
  const badge = badgeText(unread)

  const trigger = (
    <Button
      variant="ghost"
      size="icon"
      aria-label={bellLabel(unread)}
      className={cn('relative', className)}
    >
      <Bell />
      {badge ? (
        <span
          aria-hidden="true"
          className="absolute top-0.5 right-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-primary px-1 text-caption text-primary-foreground"
        >
          {badge}
        </span>
      ) : null}
    </Button>
  )

  const panel = (sheet: boolean) => (
    <NotificationPanel titleId={titleId} sheet={sheet} onNavigate={() => setOpen(false)} />
  )

  return (
    <>
      <output aria-live="polite" className="sr-only">
        {announcement}
      </output>
      {wide ? (
        <Popover open={open} onOpenChange={setOpen}>
          <PopoverTrigger asChild>{trigger}</PopoverTrigger>
          <PopoverContent
            align="end"
            aria-labelledby={titleId}
            className="flex max-h-(--radix-popover-content-available-height) w-96 flex-col p-0"
          >
            {panel(false)}
          </PopoverContent>
        </Popover>
      ) : (
        <Sheet open={open} onOpenChange={setOpen}>
          {/* A trigger, so that closing the sheet gives the bell the focus back. */}
          <SheetTrigger asChild>{trigger}</SheetTrigger>
          <SheetContent side="right" closeLabel="Close notifications">
            <SheetDescription className="sr-only">
              What needs you, what failed and what finished
            </SheetDescription>
            {panel(true)}
          </SheetContent>
        </Sheet>
      )}
    </>
  )
}

function NotificationPanel({
  titleId,
  sheet,
  onNavigate,
}: {
  titleId: string
  /** In the sheet, the heading is the dialog's title. */
  sheet: boolean
  onNavigate: () => void
}) {
  const client = useQueryClient()
  const [filter, setFilter] = useState<NotificationFilter>('all')
  const list = useInfiniteQuery(notificationsQuery(filter))
  const unread = useUnreadCount()
  const readAll = useReadAllNotifications()
  const up = useSyncExternalStore(daemonUp.subscribe, daemonUp.get)
  const projects = useQuery(infoQuery).data?.projects
  const cronJobs = useQuery(cronJobsQuery).data
  const known: Known = {
    projects: projects?.map((p) => p.repo) ?? [],
    cronJobs: cronJobs?.map((j) => j.id),
  }
  const items = list.data?.pages.flatMap((p) => p.notifications) ?? []
  const shown = FILTERS.find((f) => f.value === filter) ?? FILTERS[0]

  let body
  if (!list.data && up === false) {
    body = (
      <EmptyState icon={WifiOff} title="The daemon is not reachable" className="py-10">
        The notifications show once it answers again.
      </EmptyState>
    )
  } else if (list.isError && !list.data) {
    body = (
      <ErrorState
        error={list.error}
        retry={() => void list.refetch()}
        className="m-4 sm:flex-col"
      />
    )
  } else if (!list.data) {
    body = (
      <ul aria-label="Loading notifications" className="flex flex-col">
        {[0, 1, 2].map((i) => (
          <li key={i} className="flex gap-3 border-b border-border px-4 py-3">
            <Skeleton className="size-4 shrink-0 rounded-full" />
            <div className="flex flex-1 flex-col gap-2">
              <Skeleton className="h-4 w-3/4" />
              <Skeleton className="h-3 w-1/2" />
            </div>
          </li>
        ))}
      </ul>
    )
  } else if (!items.length) {
    body = (
      <EmptyState
        icon={filter === 'all' ? BellOff : CircleCheck}
        title={shown?.empty ?? ''}
        className="py-10"
      >
        {shown?.hint}
      </EmptyState>
    )
  } else {
    body = (
      <>
        <ul className="flex flex-col">
          {items.map((n) => (
            <li key={n.id} className="border-b border-border last:border-b-0">
              <NotificationItem
                notification={n}
                target={notificationTarget(n, known)}
                onNavigate={onNavigate}
              />
            </li>
          ))}
        </ul>
        {list.hasNextPage ? (
          <div className="flex flex-col items-center gap-2 p-3">
            <Button
              size="sm"
              variant="ghost"
              disabled={list.isFetchingNextPage}
              onClick={() => void list.fetchNextPage()}
            >
              {list.isFetchingNextPage ? 'Loading…' : 'Load older'}
            </Button>
            {list.isFetchNextPageError ? (
              <p role="alert" className="text-label text-destructive">
                Could not load older notifications: {errorText(list.error)}
              </p>
            ) : null}
          </div>
        ) : null}
      </>
    )
  }

  const heading = (
    // The sheet's title names the dialog with an id of its own.
    <h2 id={sheet ? undefined : titleId} className="flex-1 text-control font-semibold">
      Notifications
    </h2>
  )

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex items-center gap-2 border-b border-border px-4 py-3 pr-12 sm:pr-4">
        {sheet ? <SheetTitle asChild>{heading}</SheetTitle> : heading}
        <Button
          size="sm"
          variant="ghost"
          disabled={unread === 0 || readAll.isPending}
          onClick={() => {
            const upTo = newestNotification(client)
            if (upTo !== undefined) readAll.mutate(upTo)
          }}
        >
          <CheckCheck />
          Mark all as read
        </Button>
      </div>
      <ToggleGroup
        type="single"
        aria-label="Show"
        value={filter}
        onValueChange={(value) => {
          const next = FILTERS.find((f) => f.value === value)
          if (next) setFilter(next.value)
        }}
        className="flex-wrap gap-1 border-b border-border px-3 py-2"
      >
        {FILTERS.map((f) => (
          <ToggleGroupItem key={f.value} value={f.value} size="sm">
            {f.label}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
      {up === false && list.data ? (
        <p className="flex items-center gap-2 border-b border-border px-4 py-2 text-label text-muted-foreground">
          <WifiOff className="size-3.5 shrink-0" aria-hidden="true" />
          The daemon is not reachable: this list may be out of date.
        </p>
      ) : null}
      <div className="min-h-0 flex-1 overflow-y-auto sm:max-h-96">{body}</div>
    </div>
  )
}

/** One notification: a link to what it is about, or a row that can be marked read. */
function NotificationItem({
  notification: n,
  target,
  onNavigate,
}: {
  notification: Notification
  target: ReturnType<typeof notificationTarget>
  onNavigate: () => void
}) {
  const read = useReadNotification()
  const unread = n.read_at === null
  const resolved = n.resolved_at !== null
  const severity = SEVERITY[n.severity]
  const Icon = resolved ? CircleCheck : severity.icon
  const entity = entityLabel(n)

  const content = (
    <>
      <span className="mt-0.5 shrink-0" title={resolved ? 'Resolved' : severity.label}>
        <Icon
          className={cn('size-4', resolved ? 'text-muted-foreground' : severity.tone)}
          aria-hidden="true"
        />
        <span className="sr-only">{resolved ? 'Resolved: ' : `${severity.label}: `}</span>
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex items-start gap-2">
          <span
            className={cn(
              'min-w-0 flex-1 text-body-sm break-words',
              unread ? 'font-semibold text-foreground' : 'text-foreground',
            )}
          >
            {n.title}
            {n.count > 1 ? <span className="text-muted-foreground"> ({n.count} times)</span> : null}
          </span>
          {unread ? (
            <span className="mt-1.5 size-2 shrink-0 rounded-full bg-primary">
              <span className="sr-only">Unread</span>
            </span>
          ) : null}
        </span>
        {n.description ? (
          <span className="line-clamp-2 text-label break-words text-muted-foreground">
            {n.description}
          </span>
        ) : null}
        <span className="flex flex-wrap items-center gap-x-2 text-caption text-muted-foreground">
          <time dateTime={n.updated_at} title={stamp(n.updated_at)}>
            {relative(n.updated_at)}
          </time>
          {entity ? <span className="truncate font-mono">{entity}</span> : null}
          {resolved ? <span>Resolved</span> : null}
        </span>
      </span>
    </>
  )

  const rowClass = 'flex w-full gap-3 px-4 py-3 text-left'
  if (target) {
    return (
      <Link
        {...target}
        onClick={() => {
          if (unread) read.mutate(n.id)
          onNavigate()
        }}
        className={cn(
          rowClass,
          'transition-colors duration-(--duration-fast) outline-none hover:bg-secondary focus-visible:bg-secondary focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset',
        )}
      >
        {content}
      </Link>
    )
  }
  return (
    <div className={rowClass}>
      {content}
      {unread ? (
        <Button
          size="icon-sm"
          variant="ghost"
          aria-label="Mark as read"
          title="Mark as read"
          disabled={read.isPending}
          onClick={() => read.mutate(n.id)}
          className="shrink-0"
        >
          <CheckCheck />
        </Button>
      ) : null}
    </div>
  )
}
