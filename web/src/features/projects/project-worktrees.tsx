import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { HardDrive } from 'lucide-react'
import { ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { USAGE } from '@/features/disk/disk-page'
import { SizeValue } from '@/features/disk/size-value'
import {
  bySize,
  measuring,
  progress,
  total,
  useWorktreeSizes,
  worktreeKey,
} from '@/features/disk/sizes'
import { TicketLink } from '@/features/tickets/ticket-link'
import { worktreesQuery } from '@/lib/api/queries'
import type { Worktree } from '@/lib/api/types'
import { size } from '@/lib/format'
import { spanLabel } from '@/lib/settings'
import { useProject } from './project-context'
import { Section } from './section'

/** The project's worktrees on disk. */
export function projectWorktrees(all: Worktree[] | undefined, repo: string): Worktree[] {
  return (all ?? []).filter((w) => w.repo.toLowerCase() === repo.toLowerCase())
}

export function ProjectWorktrees() {
  const { project: p } = useProject()
  const query = useQuery(worktreesQuery)
  const listed = projectWorktrees(query.data?.worktrees, p.repo)
  const sizes = useWorktreeSizes(listed)
  // Largest first, as the sizes come in.
  const mine = bySize(listed, sizes)
  const sum = total(mine, sizes)
  const keep = p.settings.workspace.keep_blocked
  return (
    <Section
      icon={HardDrive}
      title="Worktrees"
      description={
        <>
          {keep === 'forever'
            ? 'Blocked tickets keep their worktree until they end.'
            : `Blocked tickets keep their worktree for ${spanLabel(keep)}.`}{' '}
          <Link to="/disk" className="text-primary hover:underline">
            Free space on the Disk page
          </Link>
          .
        </>
      }
    >
      {query.isPending ? (
        <Skeleton className="h-24" />
      ) : query.isError ? (
        <ErrorState error={query.error} retry={() => void query.refetch()} />
      ) : !mine.length ? (
        <p className="text-body-sm text-muted-foreground">No worktrees on disk.</p>
      ) : (
        <>
          <p className="mb-2 text-label text-muted-foreground">
            {mine.length} {mine.length === 1 ? 'worktree' : 'worktrees'},{' '}
            {sum.partial ? `at least ${size(sum.bytes)}` : size(sum.bytes)}
            {measuring(mine, sizes)
              ? ` (measuring: ${progress(mine, sizes).done} of ${mine.length})`
              : null}
          </p>
          <ul className="flex flex-col divide-y divide-border">
            {mine.map((w) => (
              <li key={worktreeKey(w)} className="flex items-center gap-3 py-2">
                <div className="flex min-w-0 flex-1 flex-col">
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
                  <span
                    className="truncate font-mono text-caption text-muted-foreground"
                    title={w.path}
                  >
                    {w.host ? `${w.host}: ${w.path}` : w.path}
                  </span>
                </div>
                <Badge tone={USAGE[w.usage].tone}>{USAGE[w.usage].label}</Badge>
                <span className="w-20 text-right tabular-nums">
                  <SizeValue worktree={w} sizes={sizes} />
                </span>
              </li>
            ))}
          </ul>
        </>
      )}
    </Section>
  )
}

/** One project: its tickets, agents, activity, worktrees and settings. */
