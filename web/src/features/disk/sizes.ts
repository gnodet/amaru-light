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
 * A lower bound on the bytes of some worktrees, and whether it is only a
 * bound. Only sizes measured and settled count: a size being measured again
 * may have shrunk since (a `cargo clean`), and a failed one is not known, so
 * their old bytes would overstate "at least".
 */
export function total(ws: readonly Worktree[], sizes: Sizes): { bytes: number; partial: boolean } {
  let bytes = 0
  let partial = false
  for (const w of ws) {
    const b = sizes.bytes.get(w.path)
    if (b === undefined || sizes.pending.has(w.path) || sizes.failed.has(w.path)) partial = true
    else bytes += b
  }
  return { bytes, partial }
}

/** How many of these worktrees are measured (or failed), out of how many. */
export function progress(ws: readonly Worktree[], sizes: Sizes): { done: number; of: number } {
  return { done: ws.filter((w) => !sizes.pending.has(w.path)).length, of: ws.length }
}

/** Whether some of these worktrees are being measured now. */
export function measuring(ws: readonly Worktree[], sizes: Sizes): boolean {
  return ws.some((w) => sizes.pending.has(w.path))
}

/** Largest first; those not measured yet last, in the order listed. */
export function bySize(ws: readonly Worktree[], sizes: Sizes): Worktree[] {
  return ws.toSorted((a, b) => (sizes.bytes.get(b.path) ?? -1) - (sizes.bytes.get(a.path) ?? -1))
}

/** The worktrees whose build output can be freed now. */
export function cleanable(ws: readonly Worktree[]): Worktree[] {
  return ws.filter((w) => w.build?.cleanable)
}

/**
 * At most how much freeing the build output of these worktrees gives: their
 * whole size, since only the project's command knows what it removes.
 * `null` while some are not measured: no bound is known yet.
 */
export function upTo(ws: readonly Worktree[], sizes: Sizes): number | null {
  const t = total(ws, sizes)
  return t.partial ? null : t.bytes
}
