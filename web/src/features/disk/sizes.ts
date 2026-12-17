import { useQueries } from '@tanstack/react-query'
import { worktreeSizeQuery } from '@/lib/api/queries'
import type { Worktree } from '@/lib/api/types'

/** What is known of the worktrees' sizes while they are measured one by one. */
export interface Sizes {
  /** Bytes of each worktree measured, by path. */
  bytes: ReadonlyMap<string, number>
  /** Paths being measured now, a first time or again. */
  pending: ReadonlySet<string>
  /** Paths that could not be measured. */
  failed: ReadonlySet<string>
}

/** Measure every worktree; the sizes come in as the daemon finds them. */
export function useWorktreeSizes(worktrees: readonly Worktree[]): Sizes {
  return useQueries({
    queries: worktrees.map((w) => worktreeSizeQuery(w.path)),
    combine: (results) => {
      const bytes = new Map<string, number>()
      const pending = new Set<string>()
      const failed = new Set<string>()
      results.forEach((r, i) => {
        const path = worktrees[i]?.path
        if (path === undefined) return
        if (r.data) bytes.set(path, r.data.bytes)
        if (r.isFetching) pending.add(path)
        else if (r.isError) failed.add(path)
      })
      return { bytes, pending, failed }
    },
  })
}

/**
 * The bytes known of some worktrees, and whether some are not known: still
 * being measured, or failed (a failed re-measure keeps its old bytes, which
 * no longer count).
 */
export function total(ws: readonly Worktree[], sizes: Sizes): { bytes: number; partial: boolean } {
  let bytes = 0
  let partial = false
  for (const w of ws) {
    const b = sizes.bytes.get(w.path)
    if (b === undefined || sizes.pending.has(w.path) || sizes.failed.has(w.path)) partial = true
    if (!sizes.failed.has(w.path)) bytes += b ?? 0
  }
  return { bytes, partial }
}

/** Whether some of these worktrees are being measured now. */
export function measuring(ws: readonly Worktree[], sizes: Sizes): boolean {
  return ws.some((w) => sizes.pending.has(w.path))
}

/** Largest first; those not measured yet last, in the order listed. */
export function bySize(ws: readonly Worktree[], sizes: Sizes): Worktree[] {
  return ws.toSorted((a, b) => (sizes.bytes.get(b.path) ?? -1) - (sizes.bytes.get(a.path) ?? -1))
}
