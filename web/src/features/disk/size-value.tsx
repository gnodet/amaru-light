import { Skeleton } from '@/components/ui/skeleton'
import { size } from '@/lib/format'
import type { Sizes } from './sizes'

/** One worktree's size: a placeholder while it is measured the first time. */
export function SizeValue({ path, sizes }: { path: string; sizes: Sizes }) {
  const again = sizes.pending.has(path)
  // A failed measure, even one that left an old size behind.
  if (sizes.failed.has(path) && !again) {
    return (
      <span className="text-muted-foreground" title="Could not measure this worktree">
        <span aria-hidden="true">—</span>
        <span className="sr-only">Could not measure this worktree</span>
      </span>
    )
  }
  const bytes = sizes.bytes.get(path)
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
