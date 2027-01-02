import { useQueries } from '@tanstack/react-query'
import { worktreeSizeQuery } from '@/lib/api/queries'
import type { BuildFreed, DiskSpace, Worktree, Worktrees } from '@/lib/api/types'
import { size } from '@/lib/format'

/**
 * What names a worktree: its machine and its path, since two machines can
 * have the same path.
 */
export function worktreeKey(w: Pick<Worktree, 'host' | 'path'>): string {
  return `${w.host ?? ''}\0${w.path}`
}

/** What is known of the worktrees' sizes while they are measured one by one. */
export interface Sizes {
  /** Bytes of each worktree measured, by `worktreeKey`. */
  bytes: ReadonlyMap<string, number>
  /** Worktrees being measured now, a first time or again. */
  pending: ReadonlySet<string>
  /** Worktrees that could not be measured: their size is unknown. */
  failed: ReadonlySet<string>
}

/** Measure every worktree; the sizes come in as the daemons find them. */
export function useWorktreeSizes(worktrees: readonly Worktree[]): Sizes {
  return useQueries({
    queries: worktrees.map((w) => worktreeSizeQuery(w)),
    combine: (results) => {
      const bytes = new Map<string, number>()
      const pending = new Set<string>()
      const failed = new Set<string>()
      results.forEach((r, i) => {
        const w = worktrees[i]
        if (w === undefined) return
        const key = worktreeKey(w)
        if (r.data) bytes.set(key, r.data.bytes)
        if (r.isFetching) pending.add(key)
        else if (r.isError) failed.add(key)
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
    const key = worktreeKey(w)
    const b = sizes.bytes.get(key)
    if (b === undefined || sizes.pending.has(key) || sizes.failed.has(key)) partial = true
    else bytes += b
  }
  return { bytes, partial }
}

/** How many of these worktrees are measured (or failed), out of how many. */
export function progress(ws: readonly Worktree[], sizes: Sizes): { done: number; of: number } {
  return { done: ws.filter((w) => !sizes.pending.has(worktreeKey(w))).length, of: ws.length }
}

/** Whether some of these worktrees are being measured now. */
export function measuring(ws: readonly Worktree[], sizes: Sizes): boolean {
  return ws.some((w) => sizes.pending.has(worktreeKey(w)))
}

/** Largest first; those not measured yet last, in the order listed. */
export function bySize(ws: readonly Worktree[], sizes: Sizes): Worktree[] {
  const of = (w: Worktree) => sizes.bytes.get(worktreeKey(w)) ?? -1
  return ws.toSorted((a, b) => of(b) - of(a))
}

/** One machine on the Disk page and its worktrees. */
export interface Machine {
  /** The host's name; `null` for the daemon's machine. */
  host: string | null
  /** Whether its worktrees and disk could be read. */
  available: boolean
  disk: DiskSpace | null
  /** Why it is unavailable. */
  error: string | null
  worktrees: Worktree[]
}

/**
 * The daemon's machine first, then each host as the daemon lists them, with
 * the worktrees of each, in the order given.
 */
export function byMachine(data: Worktrees, ws: readonly Worktree[]): Machine[] {
  const on = (host: string | null) => ws.filter((w) => w.host === host)
  return [
    { host: null, available: true, disk: data.disk, error: null, worktrees: on(null) },
    ...data.hosts.map((h) => ({
      host: h.name,
      available: h.available,
      disk: h.disk,
      error: h.error,
      worktrees: on(h.name),
    })),
  ]
}

/** The worktrees whose build output can be freed now. */
export function cleanable(ws: readonly Worktree[]): Worktree[] {
  return ws.filter((w) => w.build?.cleanable)
}

/**
 * What freeing build output gave, in words: "Freed 2.0 KB.", or "at least"
 * when some sizes could not be measured, which never count as 0 B.
 */
export function freedText(r: Pick<BuildFreed, 'freed_bytes' | 'unknown_sizes'>): string {
  return r.unknown_sizes
    ? `Freed at least ${size(r.freed_bytes)}; ${r.unknown_sizes} of unknown size.`
    : `Freed ${size(r.freed_bytes)}.`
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
