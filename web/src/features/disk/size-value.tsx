import { Skeleton } from '@/components/ui/skeleton'
import { size } from '@/lib/format'
import type { Sizes } from './sizes'

/** One worktree's size: a placeholder while it is measured the first time. */
export function SizeValue({ path, sizes }: { path: string; sizes: Sizes }) {
  const bytes = sizes.bytes.get(path)
  if (bytes !== undefined) {
    // Measured before and being measured again: the old size, dimmed.
    const again = sizes.pending.has(path)
    return (
      <span className={again ? 'text-muted-foreground' : undefined} aria-busy={again || undefined}>
        {size(bytes)}
      </span>
    )
  }
  if (sizes.failed.has(path)) {
    return (
      <span className="text-muted-foreground" title="Could not measure this worktree">
        —
      </span>
    )
  }
  return <Skeleton className="ml-auto inline-block h-4 w-14 align-middle" aria-label="Measuring" />
}
