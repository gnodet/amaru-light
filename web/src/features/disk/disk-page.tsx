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
  byMachine,
  bySize,
  cleanable,
  freedText,
  type Machine,
  measuring,
  progress,
  type Sizes,
  total,
  upTo,
  useWorktreeSizes,
  worktreeKey,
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

/** The name of a machine on the page; the daemon's is "Server", not the reader's computer. */
export function machineName(host: string | null): string {
  return host ?? 'Server'
}

/**
 * Deletes worktrees on the daemon's machine only: give it those. With hosts,
 * it says that the daemon deletes the hosts' left-over worktrees itself.
 */
function CleanCard({
  leftover,
  blocked,
  sizes,
  hosts,
}: {
  leftover: Worktree[]
  blocked: Worktree[]
  sizes: Sizes
  hosts: boolean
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
          {hosts ? (
            <span className="mt-1 block text-muted-foreground">
              Deletes the worktrees on the server. The daemon deletes the left-over worktrees on
              hosts on its next poll.
            </span>
          ) : null}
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
                key={worktreeKey(w)}
                className="flex items-center justify-between gap-3 border-b border-border px-3 py-2 last:border-0"
              >
                <span className="min-w-0 truncate font-mono" title={w.path}>
                  {w.reference ?? w.path.split('/').pop()}
                </span>
                <span className="shrink-0 text-muted-foreground tabular-nums">
                  <SizeValue worktree={w} sizes={sizes} />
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
                      r.unknown_sizes
                        ? `Freed at least ${size(r.freed_bytes)}; ${plural(r.unknown_sizes, 'size', 'sizes')} unknown.`
                        : `Freed ${size(r.freed_bytes)}.`,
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
/**
 * Free the build output of the worktrees kept for review, blocked, or waiting for a slot,
 * keeping the worktrees: on the daemon's machine and on the hosts, exactly those the
 * dialog lists.
 */
function FreeBuildCard({
  ready,
  sizes,
  hosts,
}: {
  ready: Worktree[]
  sizes: Sizes
  /** Show the machine each worktree is on. */
  hosts: boolean
}) {
  const free = useFreeBuild()
  const bound = upTo(ready, sizes)
  const most = bound === null ? '' : ` (≤ ${size(bound)})`
  return (
    <Card className="flex flex-col gap-4 p-5 sm:flex-row sm:items-center sm:justify-between">
      <p className="text-body-sm">
        Free the build output of the worktrees kept for review, blocked, or waiting for a slot.{' '}
        <span className="text-muted-foreground">
          Each project&apos;s <code className="font-mono">workspace.clean</code> command runs in
          them{hosts ? ', on the machine each one is on' : ''}; the checkout, the branch and
          uncommitted work stay.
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
                key={worktreeKey(w)}
                className="flex items-center justify-between gap-3 border-b border-border px-3 py-2 last:border-0"
              >
                <span className="flex min-w-0 flex-col gap-0.5">
                  <span className="truncate font-mono" title={w.path}>
                    {w.reference ?? w.path.split('/').pop()}
                  </span>
                  {/* On narrow screens the machine badge is hidden: say it here. */}
                  {hosts ? (
                    <span className="truncate text-caption text-muted-foreground sm:hidden">
                      {machineName(w.host)}
                    </span>
                  ) : null}
                </span>
                {hosts ? (
                  <Badge
                    tone="neutral"
                    className="ml-auto hidden max-w-32 shrink-0 truncate sm:inline-flex"
                  >
                    {machineName(w.host)}
                  </Badge>
                ) : null}
                <span className="shrink-0 text-muted-foreground tabular-nums">
                  ≤ <SizeValue worktree={w} sizes={sizes} />
                </span>
              </li>
            ))}
          </ul>
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <AlertDialogCancel>Not now</AlertDialogCancel>
            <AlertDialogAction
              onClick={() =>
                free.mutate(ready, {
                  onSuccess: (r) => {
                    if (r.freed.length || (!r.failed.length && !r.offline.length)) {
                      toast.success(
                        `Freed ${plural(r.freed.length, 'build output', 'build outputs')}`,
                        freedText(r),
                      )
                    }
                    for (const f of r.failed) {
                      toast.error(`Could not free ${f.reference}`, f.error ?? undefined)
                    }
                    for (const o of r.offline) {
                      const left = plural(o.worktrees.length, 'worktree', 'worktrees')
                      toast.error(
                        `Could not reach ${o.host}`,
                        `${left} left as they are: ${o.error}`,
                      )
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

function WorktreeTable({
  worktrees,
  sizes,
  machines,
}: {
  worktrees: Worktree[]
  sizes: Sizes
  /** Show the machine each worktree is on. */
  machines: boolean
}) {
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
            {machines ? <TableHead className="hidden sm:table-cell">Machine</TableHead> : null}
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
              <TableRow key={worktreeKey(w)}>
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
                      {/* On narrow screens the machine column is hidden: say it here. */}
                      {machines ? (
                        <span className="sm:hidden">{machineName(w.host)} · </span>
                      ) : null}
                      {w.state ? `${stateLabel(w.state)} · ${folder}` : folder}
                    </span>
                  </div>
                </TableCell>
                {machines ? (
                  <TableCell className="hidden w-32 max-w-32 sm:table-cell">
                    <Badge tone="neutral" className="max-w-full truncate">
                      {machineName(w.host)}
                    </Badge>
                  </TableCell>
                ) : null}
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
                <TableCell className="w-24 text-right whitespace-nowrap tabular-nums">
                  <SizeValue worktree={w} sizes={sizes} />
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
  const hosts = Boolean(data?.hosts.length)
  const machines = data ? byMachine(data, all) : []
  // The clean card deletes on the daemon's machine only; the daemon deletes the
  // hosts' left-over worktrees itself. Build output is freed on every machine.
  const mine = all.filter((w) => w.host === null)
  const leftover = mine.filter((w) => w.usage === 'leftover')
  const blocked = mine.filter((w) => w.usage === 'blocked')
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
          {hosts ? (
            machines.map((m) => <MachineTiles key={m.host ?? ''} machine={m} sizes={sizes} named />)
          ) : (
            <MachineTiles machine={here(data.disk, all)} sizes={sizes} />
          )}
          <CleanCard leftover={leftover} blocked={blocked} sizes={sizes} hosts={hosts} />
          {freeable ? <FreeBuildCard ready={ready} sizes={sizes} hosts={hosts} /> : null}
          <Retention />
          {inProgress ? <Measuring {...progress(all, sizes)} /> : null}
          {all.length ? (
            <WorktreeTable worktrees={all} sizes={sizes} machines={hosts} />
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

/** The daemon's machine, as `byMachine` gives it. */
function here(disk: Machine['disk'], worktrees: Worktree[]): Machine {
  return { host: null, available: true, disk, error: null, worktrees }
}

/**
 * One machine's free space and the worktrees it holds. Named when there are
 * hosts; an unavailable host shows dashes and why, never 0 B.
 */
function MachineTiles({
  machine: m,
  sizes,
  named,
}: {
  machine: Machine
  sizes: Sizes
  named?: boolean
}) {
  const leftover = m.worktrees.filter((w) => w.usage === 'leftover')
  const blocked = m.worktrees.filter((w) => w.usage === 'blocked')
  const name = machineName(m.host)
  const tiles = (
    <>
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Tile
          value={m.disk ? size(m.disk.free_bytes) : '—'}
          label={m.disk ? `free of ${size(m.disk.size_bytes)}` : 'free space unknown'}
        />
        {m.available ? (
          <>
            <Tile
              value={sizeOf(m.worktrees, sizes)}
              label={`in ${plural(m.worktrees.length, 'worktree', 'worktrees')}`}
              busy={measuring(m.worktrees, sizes)}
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
          </>
        ) : (
          <>
            <Tile value="—" label="worktrees unknown" />
            <Tile value="—" label="left over unknown" />
            <Tile value="—" label="blocked tickets unknown" />
          </>
        )}
      </div>
      {m.disk ? (
        // The tiles above say the same in words.
        <div className="h-2 overflow-hidden rounded-full bg-muted" aria-hidden="true">
          <DiskBar used={1 - m.disk.free_bytes / Math.max(1, m.disk.size_bytes)} />
        </div>
      ) : null}
    </>
  )
  if (!named) return tiles
  return (
    <section aria-label={name} className="flex flex-col gap-3">
      <h2 className="flex items-center gap-2 text-subheading">
        <span className="min-w-0 truncate">{name}</span>
        {m.available ? null : <Badge tone="muted">Unavailable</Badge>}
      </h2>
      {!m.available && m.error ? (
        <p className="-mt-2 text-label text-muted-foreground">{m.error}</p>
      ) : null}
      {tiles}
    </section>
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
