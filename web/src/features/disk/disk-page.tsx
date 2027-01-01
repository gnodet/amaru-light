import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Clock, Eraser, FolderOpen, LoaderCircle, RefreshCw, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Callout, EmptyState, ErrorState, errorText, PageHeader } from '@/components/app/page'
import { Pagination } from '@/components/app/pagination'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogTitle,
  AlertDialogTrigger,
} from '@/components/ui/alert-dialog'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { toast } from '@/components/ui/toast'
import { TicketLink } from '@/features/tickets/ticket-link'
import { infoQuery, keys, useClean, useFreeBuild, worktreesQuery } from '@/lib/api/queries'
import { pageCount } from '@/lib/pagination'
import { spanLabel } from '@/lib/settings'
import type { Worktree, WorktreeUsage } from '@/lib/api/types'
import { plural, relative, size } from '@/lib/format'
import { stateLabel } from '@/lib/tickets'
import { SizeValue } from './size-value'
import {
  bySize,
  cleanable,
  measuring,
  progress,
  type Sizes,
  total,
  upTo,
  useWorktreeSizes,
} from './sizes'

export const USAGE: Record<WorktreeUsage, { label: string; tone: 'info' | 'warning' | 'muted' }> = {
  active: { label: 'In use', tone: 'info' },
  blocked: { label: 'Blocked', tone: 'warning' },
  leftover: { label: 'Left over', tone: 'muted' },
}

function Tile({ value, label, busy }: { value: string; label: string; busy?: boolean }) {
  return (
    <Card className="flex flex-col gap-1 p-4" aria-busy={busy || undefined}>
      <span className="flex items-center gap-2 text-heading tabular-nums">
        {value}
        {busy ? (
          <LoaderCircle className="size-4 animate-spin text-muted-foreground" aria-hidden="true" />
        ) : null}
      </span>
      <span className="text-label text-muted-foreground">{label}</span>
    </Card>
  )
}

/** The bytes of some worktrees: "at least" while some are still being measured. */
function sizeOf(ws: readonly Worktree[], sizes: Sizes): string {
  const t = total(ws, sizes)
  return t.partial && ws.length ? `≥ ${size(t.bytes)}` : size(t.bytes)
}

function CleanCard({
  leftover,
  blocked,
  sizes,
}: {
  leftover: Worktree[]
  blocked: Worktree[]
  sizes: Sizes
}) {
  const [withBlocked, setWithBlocked] = useState(false)
  const clean = useClean()
  const chosen = withBlocked ? [...leftover, ...blocked] : leftover
  const freed = total(chosen, sizes)
  const what = withBlocked
    ? 'left-over worktrees and those of blocked tickets'
    : 'left-over worktrees'

  return (
    <Card className="flex flex-col gap-4 p-5 sm:flex-row sm:items-center sm:justify-between">
      <Label className="items-start text-body-sm font-normal">
        <Checkbox
          checked={withBlocked}
          disabled={!blocked.length}
          onCheckedChange={(v) => setWithBlocked(v === true)}
          className="mt-0.5"
        />
        <span>
          Also delete the worktrees of blocked tickets.{' '}
          <span className="text-muted-foreground">
            Their branches stay, and unblocking recreates them.
          </span>
        </span>
      </Label>
      <AlertDialog>
        <AlertDialogTrigger asChild>
          <Button
            variant="destructive"
            disabled={!chosen.length || clean.isPending}
            className="shrink-0"
          >
            {clean.isPending ? <LoaderCircle className="animate-spin" /> : <Trash2 />}
            {clean.isPending
              ? 'Deleting…'
              : `Delete ${plural(chosen.length, 'worktree', 'worktrees')} (${sizeOf(chosen, sizes)})`}
          </Button>
        </AlertDialogTrigger>
        <AlertDialogContent className="max-w-lg">
          <div className="flex flex-col gap-2">
            <AlertDialogTitle>Delete the {what}?</AlertDialogTitle>
            <AlertDialogDescription>
              Build output included; branches stay. This frees{' '}
              {freed.partial ? `at least ${size(freed.bytes)}` : size(freed.bytes)}.
            </AlertDialogDescription>
          </div>
          <ul className="max-h-56 overflow-auto rounded-md border border-border bg-canvas text-label">
            {chosen.map((w) => (
              <li
                key={w.path}
                className="flex items-center justify-between gap-3 border-b border-border px-3 py-2 last:border-0"
              >
                <span className="min-w-0 truncate font-mono" title={w.path}>
                  {w.reference ?? w.path.split('/').pop()}
                </span>
                <span className="shrink-0 text-muted-foreground tabular-nums">
                  <SizeValue path={w.path} sizes={sizes} />
                </span>
              </li>
            ))}
          </ul>
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <AlertDialogCancel>Keep them</AlertDialogCancel>
            <AlertDialogAction
              destructive
              onClick={() =>
                clean.mutate(withBlocked, {
                  onSuccess: (r) => {
                    toast.success(
                      `Deleted ${plural(r.deleted.length, 'worktree', 'worktrees')}`,
                      `Freed ${size(r.freed_bytes)}.`,
                    )
                    for (const f of r.failed) {
                      toast.error(`Could not delete ${f.path}`, f.error ?? undefined)
                    }
                    setWithBlocked(false)
                  },
                  onError: (e) => toast.error('Could not delete the worktrees', errorText(e)),
                })
              }
            >
              Delete
            </AlertDialogAction>
          </div>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  )
}

/**
 * Free the build output of the worktrees kept for review, blocked, or waiting for a slot,
 * keeping the worktrees.
 */
function FreeBuildCard({ ready, sizes }: { ready: Worktree[]; sizes: Sizes }) {
  const free = useFreeBuild()
  const bound = upTo(ready, sizes)
  const most = bound === null ? '' : ` (≤ ${size(bound)})`
  return (
    <Card className="flex flex-col gap-4 p-5 sm:flex-row sm:items-center sm:justify-between">
      <p className="text-body-sm">
        Free the build output of the worktrees kept for review, blocked, or waiting for a slot.{' '}
        <span className="text-muted-foreground">
          Each project&apos;s <code className="font-mono">workspace.clean</code> command runs in
          them; the checkout, the branch and uncommitted work stay.
        </span>
      </p>
      <AlertDialog>
        <AlertDialogTrigger asChild>
          <Button disabled={!ready.length || free.isPending} className="shrink-0">
            {free.isPending ? <LoaderCircle className="animate-spin" /> : <Eraser />}
            {free.isPending
              ? 'Freeing…'
              : `Free ${plural(ready.length, 'build output', 'build outputs')}${most}`}
          </Button>
        </AlertDialogTrigger>
        <AlertDialogContent className="max-w-lg">
          <div className="flex flex-col gap-2">
            <AlertDialogTitle>Free the build output of these worktrees?</AlertDialogTitle>
            <AlertDialogDescription>
              The worktrees stay; the next step of their tickets builds again. Sizes are of the
              whole worktree, so this frees at most {bound === null ? 'their total' : size(bound)}.
            </AlertDialogDescription>
          </div>
          <ul className="max-h-56 overflow-auto rounded-md border border-border bg-canvas text-label">
            {ready.map((w) => (
              <li
                key={w.path}
                className="flex items-center justify-between gap-3 border-b border-border px-3 py-2 last:border-0"
              >
                <span className="min-w-0 truncate font-mono" title={w.path}>
                  {w.reference ?? w.path.split('/').pop()}
                </span>
                <span className="shrink-0 text-muted-foreground tabular-nums">
                  ≤ <SizeValue path={w.path} sizes={sizes} />
                </span>
              </li>
            ))}
          </ul>
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <AlertDialogCancel>Not now</AlertDialogCancel>
            <AlertDialogAction
              onClick={() =>
                free.mutate(undefined, {
                  onSuccess: (r) => {
                    if (r.freed.length || !r.failed.length) {
                      toast.success(
                        `Freed ${plural(r.freed.length, 'build output', 'build outputs')}`,
                        `Freed ${size(r.freed_bytes)}.`,
                      )
                    }
                    for (const f of r.failed) {
                      toast.error(`Could not free ${f.reference}`, f.error ?? undefined)
                    }
                  },
                  onError: (e) => toast.error('Could not free the build output', errorText(e)),
                })
              }
            >
              Free
            </AlertDialogAction>
          </div>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  )
}

const WORKTREE_PAGE_SIZES = [25, 50, 100] as const

function WorktreeTable({ worktrees, sizes }: { worktrees: Worktree[]; sizes: Sizes }) {
  const [perPage, setPerPage] = useState<number>(WORKTREE_PAGE_SIZES[0])
  const [wanted, setPage] = useState(1)
  // The list can shrink under the page shown, as worktrees are deleted.
  const page = Math.min(wanted, pageCount(worktrees.length, perPage))
  const shown = worktrees.slice((page - 1) * perPage, page * perPage)
  return (
    <Card className="overflow-hidden">
      <Table>
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead>Ticket</TableHead>
            <TableHead className="hidden md:table-cell">Worktree</TableHead>
            <TableHead>Use</TableHead>
            <TableHead className="text-right">Size</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {shown.map((w) => {
            const folder = w.path.split('/').pop() ?? w.path
            const usage = USAGE[w.usage]
            return (
              <TableRow key={w.path}>
                <TableCell className="max-w-0 md:w-1/3">
                  <div className="flex min-w-0 flex-col gap-0.5">
                    {w.ticket ? (
                      <TicketLink
                        id={w.ticket}
                        className="truncate font-mono text-control text-primary hover:underline"
                      >
                        {w.reference}
                      </TicketLink>
                    ) : (
                      <span className="text-control">No ticket</span>
                    )}
                    <span className="truncate text-caption text-muted-foreground" title={w.path}>
                      {w.state ? `${stateLabel(w.state)} · ${folder}` : folder}
                    </span>
                  </div>
                </TableCell>
                <TableCell className="hidden max-w-0 md:table-cell">
                  <span
                    className="block truncate font-mono text-caption text-muted-foreground"
                    title={w.path}
                  >
                    {w.path}
                  </span>
                </TableCell>
                <TableCell className="w-28">
                  <div className="flex flex-col items-start gap-0.5">
                    <Badge tone={usage.tone}>{usage.label}</Badge>
                    {w.build?.freed && w.build.cleaned_at ? (
                      <span
                        className="text-caption text-muted-foreground"
                        title={w.build.cleaned_at}
                      >
                        Build freed {relative(w.build.cleaned_at)}
                      </span>
                    ) : null}
                  </div>
                </TableCell>
                <TableCell className="w-24 text-right tabular-nums">
                  <SizeValue path={w.path} sizes={sizes} />
                </TableCell>
              </TableRow>
            )
          })}
        </TableBody>
      </Table>
      <Pagination
        page={page}
        perPage={perPage}
        total={worktrees.length}
        sizes={WORKTREE_PAGE_SIZES}
        noun="worktrees"
        onPage={setPage}
        onPerPage={(n) => {
          setPerPage(n)
          setPage(1)
        }}
      />
    </Card>
  )
}

/** How long each project keeps the worktrees of blocked tickets. */
function Retention() {
  const { data: info } = useQuery(infoQuery)
  if (!info?.projects.length) return null
  return (
    <Callout tone="info" icon={Clock} title="Blocked tickets keep their worktree">
      <ul className="flex flex-col gap-0.5">
        {info.projects.map((p) => {
          const keep = p.settings.workspace.keep_blocked
          return (
            <li key={p.repo}>
              <code className="font-mono text-code">{p.repo}</code>:{' '}
              {keep === 'forever' ? 'until the ticket ends' : `for ${spanLabel(keep)}`}
            </li>
          )
        })}
      </ul>
      <p className="mt-1 text-label text-muted-foreground">
        Set under Workspace in each project&apos;s settings; then the daemon deletes them, as Delete
        does now.
      </p>
    </Callout>
  )
}

/** How far the measuring has gone, while worktrees are still being measured. */
function Measuring({ done, of }: { done: number; of: number }) {
  return (
    <div className="flex flex-col gap-2">
      {/* Announced once: a count that changes with every size would be read out each time. */}
      <output className="sr-only">
        Measuring the sizes of {plural(of, 'worktree', 'worktrees')}.
      </output>
      <p className="flex items-center gap-2 text-body-sm text-muted-foreground" aria-hidden="true">
        <LoaderCircle className="size-4 animate-spin" />
        Measuring the worktrees: {done} of {of}. Sizes appear as they come in.
      </p>
      <div className="h-1 overflow-hidden rounded-full bg-muted" aria-hidden="true">
        <Bar share={done / Math.max(1, of)} className="h-full bg-primary" />
      </div>
    </div>
  )
}

const NONE: Worktree[] = []

export function DiskPage() {
  const client = useQueryClient()
  const query = useQuery(worktreesQuery)
  const data = query.data
  const sizes = useWorktreeSizes(data?.worktrees ?? NONE)
  const all = data ? bySize(data.worktrees, sizes) : []
  const leftover = all.filter((w) => w.usage === 'leftover')
  const blocked = all.filter((w) => w.usage === 'blocked')
  const ready = cleanable(all)
  const freeable = all.some((w) => w.build)
  const inProgress = measuring(all, sizes)
  const busy = query.isFetching || inProgress

  return (
    <>
      <PageHeader
        title="Disk"
        description="One worktree per ticket, with its build output. The daemon deletes the left-over ones on every poll; delete them here at once."
        actions={
          <Button
            onClick={() => void client.invalidateQueries({ queryKey: keys.worktrees })}
            disabled={busy}
          >
            <RefreshCw className={busy ? 'animate-spin' : undefined} />
            Refresh
          </Button>
        }
      />
      {query.isPending ? (
        <>
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            {Array.from({ length: 4 }, (_, i) => (
              <Skeleton key={i} className="h-20" />
            ))}
          </div>
          <p className="text-body-sm text-muted-foreground">Listing the worktrees…</p>
        </>
      ) : !data ? (
        <ErrorState error={query.error} retry={() => void query.refetch()} />
      ) : (
        <>
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            <Tile
              value={data.disk ? size(data.disk.free_bytes) : '—'}
              label={data.disk ? `free of ${size(data.disk.size_bytes)}` : 'free space unknown'}
            />
            <Tile
              value={sizeOf(all, sizes)}
              label={`in ${plural(all.length, 'worktree', 'worktrees')}`}
              busy={measuring(all, sizes)}
            />
            <Tile
              value={sizeOf(leftover, sizes)}
              label={`left over (${leftover.length})`}
              busy={measuring(leftover, sizes)}
            />
            <Tile
              value={sizeOf(blocked, sizes)}
              label={`blocked tickets (${blocked.length})`}
              busy={measuring(blocked, sizes)}
            />
          </div>
          {data.disk ? (
            // The tiles above say the same in words.
            <div className="h-2 overflow-hidden rounded-full bg-muted" aria-hidden="true">
              <DiskBar used={1 - data.disk.free_bytes / Math.max(1, data.disk.size_bytes)} />
            </div>
          ) : null}
          <CleanCard leftover={leftover} blocked={blocked} sizes={sizes} />
          {freeable ? <FreeBuildCard ready={ready} sizes={sizes} /> : null}
          <Retention />
          {inProgress ? <Measuring {...progress(all, sizes)} /> : null}
          {all.length ? (
            <WorktreeTable worktrees={all} sizes={sizes} />
          ) : (
            <Card>
              <EmptyState icon={FolderOpen} title="No worktrees on disk" />
            </Card>
          )}
        </>
      )}
    </>
  )
}

/** The used share of the disk. */
function DiskBar({ used }: { used: number }) {
  const pct = used * 100
  return (
    <Bar
      share={used}
      className={
        pct > 90 ? 'h-full bg-destructive' : pct > 75 ? 'h-full bg-warning' : 'h-full bg-primary'
      }
    />
  )
}

/** A bar filled to a share of its track. The width goes in through the CSSOM, which the CSP allows. */
function Bar({ share, className }: { share: number; className: string }) {
  const pct = Math.min(100, Math.max(0, share * 100))
  return (
    <div
      className={className}
      ref={(el) => {
        if (el) el.style.width = `${pct}%`
      }}
    />
  )
}
