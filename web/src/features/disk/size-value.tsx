import { Skeleton } from '@/components/ui/skeleton'
import type { Worktree } from '@/lib/api/types'
import { size } from '@/lib/format'
import { type Sizes, worktreeKey } from './sizes'

/** One worktree's size: a placeholder while it is measured the first time. */
export function SizeValue({
  worktree,
  sizes,
}: {
  worktree: Pick<Worktree, 'host' | 'path'>
  sizes: Sizes
}) {
  const key = worktreeKey(worktree)
  const again = sizes.pending.has(key)
  // A failed measure, even one that left an old size behind: unknown, never 0.
  if (sizes.failed.has(key) && !again) {
    return (
      <span className="text-muted-foreground" title="Size unknown">
        <span aria-hidden="true">—</span>
        <span className="sr-only">Size unknown</span>
      </span>
    )
  }
  const bytes = sizes.bytes.get(key)
  if (bytes !== undefined) {
    // Measured before and being measured again: the old size, dimmed.
    return (
      <span className={again ? 'text-muted-foreground' : undefined} aria-busy={again || undefined}>
        {size(bytes)}
      </span>
    )
  }
  // The skeleton is hidden from screen readers: they read the text instead.
  return (
    <>
      <Skeleton className="ml-auto inline-block h-4 w-14 align-middle" />
      <span className="sr-only">Measuring</span>
    </>
  )
}
