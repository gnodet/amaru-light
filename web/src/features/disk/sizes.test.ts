import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import type { Worktree, Worktrees } from '@/lib/api/types'
import { SizeValue } from './size-value'
import {
  byMachine,
  bySize,
  cleanable,
  freedText,
  measuring,
  progress,
  type Sizes,
  total,
  upTo,
  worktreeKey,
} from './sizes'

const wt = (path: string, host: string | null = null): Worktree => ({
  repo: 'acme/widgets',
  path,
  ticket: null,
  reference: null,
  state: null,
  usage: 'leftover',
  build: null,
  host,
})

/** The key of a worktree on the daemon's machine. */
const key = (path: string) => worktreeKey({ host: null, path })

/** Sizes of worktrees on the daemon's machine, by path. */
const sizes = (
  bytes: Record<string, number>,
  pending: string[] = [],
  failed: string[] = [],
): Sizes => {
  return {
    bytes: new Map(Object.entries(bytes).map(([p, b]) => [key(p), b])),
    pending: new Set(pending.map(key)),
    failed: new Set(failed.map(key)),
  }
}

describe('worktree sizes', () => {
  const ws = [wt('a'), wt('b'), wt('c'), wt('d')]

  it('puts the largest first and those not measured yet last, as listed', () => {
    const s = sizes({ b: 10, d: 30 }, ['a', 'c'])
    expect(bySize(ws, s).map((w) => w.path)).toEqual(['d', 'b', 'a', 'c'])
  })

  it('adds what is measured and says when some is missing', () => {
    expect(total(ws, sizes({ b: 10, d: 30 }, ['a', 'c']))).toEqual({ bytes: 40, partial: true })
    expect(total(ws, sizes({ a: 1, b: 10, c: 2, d: 30 }))).toEqual({ bytes: 43, partial: false })
  })

  it('leaves a size being measured again out of the lower bound', () => {
    // 'a' may have shrunk since its last measure: its old 5 bytes would overstate it.
    expect(total([wt('a'), wt('b')], sizes({ a: 5, b: 10 }, ['a']))).toEqual({
      bytes: 10,
      partial: true,
    })
  })

  it('counts a failed size as not known, even with an old size left', () => {
    // 'a' was never measured; 'b' kept 10 bytes from before its re-measure failed.
    expect(total(ws, sizes({ b: 10, c: 2, d: 30 }, [], ['a', 'b']))).toEqual({
      bytes: 32,
      partial: true,
    })
  })

  it('is measuring only while some size is being fetched, not after a failure', () => {
    expect(measuring(ws, sizes({ b: 10 }, ['a']))).toBe(true)
    expect(measuring(ws, sizes({ b: 10, c: 2, d: 30 }, [], ['a']))).toBe(false)
  })

  it('counts the sizes settled, measured or failed, out of all', () => {
    expect(progress(ws, sizes({ b: 10 }, ['a', 'c'], ['d']))).toEqual({ done: 2, of: 4 })
  })
})

describe('freeing build output', () => {
  const kept = (path: string, ready: boolean): Worktree => ({
    ...wt(path),
    usage: 'active',
    build: {
      cleanable: ready,
      freed: !ready,
      cleaned_at: ready ? null : '2026-12-01T09:00:00Z',
    },
  })
  const ws = [kept('a', true), kept('b', false), wt('c'), kept('d', true)]

  it('offers only the worktrees whose build output can be freed now', () => {
    expect(cleanable(ws).map((w) => w.path)).toEqual(['a', 'd'])
  })

  it('bounds what it frees by their whole size, once all are measured', () => {
    const ready = cleanable(ws)
    expect(upTo(ready, sizes({ a: 10, b: 99, d: 30 }))).toBe(40)
    expect(upTo(ready, sizes({ a: 10 }, ['d']))).toBeNull()
    expect(upTo([], sizes({}))).toBe(0)
  })
})

const data = (worktrees: Worktree[]): Worktrees => ({
  worktrees,
  disk: { size_bytes: 100, free_bytes: 40 },
  hosts: [
    { name: 'mac', available: true, disk: { size_bytes: 50, free_bytes: 10 }, error: null },
    { name: 'away', available: false, disk: null, error: 'offline' },
  ],
})
const measured = (entries: [Worktree, number][], failed: Worktree[] = []): Sizes => ({
  bytes: new Map(entries.map(([w, b]) => [worktreeKey(w), b])),
  pending: new Set(),
  failed: new Set(failed.map(worktreeKey)),
})

describe('worktrees on several machines', () => {
  it('totals each machine apart, the daemon first', () => {
    const [a, b, c] = [wt('/w/a'), wt('/w/b', 'mac'), wt('/w/c', 'mac')]
    const s = measured([
      [a, 5],
      [b, 7],
      [c, 11],
    ])
    const machines = byMachine(data([b, a, c]), [b, a, c])
    expect(machines.map((m) => m.host)).toEqual([null, 'mac', 'away'])
    expect(machines.map((m) => total(m.worktrees, s))).toEqual([
      { bytes: 5, partial: false },
      { bytes: 18, partial: false },
      { bytes: 0, partial: false },
    ])
    expect(machines[1]?.disk).toEqual({ size_bytes: 50, free_bytes: 10 })
  })

  it('counts the same path on two machines twice, each with its size', () => {
    const [here, there] = [wt('/w/same'), wt('/w/same', 'mac')]
    expect(worktreeKey(here)).not.toBe(worktreeKey(there))
    const s = measured([
      [here, 5],
      [there, 7],
    ])
    expect(total([here, there], s)).toEqual({ bytes: 12, partial: false })
  })

  it('shows an unavailable host with no worktrees and no disk', () => {
    const away = byMachine(data([wt('/w/a')]), [wt('/w/a')])[2]
    expect(away).toMatchObject({ host: 'away', available: false, disk: null, error: 'offline' })
    expect(away?.worktrees).toEqual([])
  })

  it('never counts a size it could not measure as 0', () => {
    const [ok, lost] = [wt('/w/a', 'mac'), wt('/w/b', 'mac')]
    const s = measured([[ok, 7]], [lost])
    expect(total([ok, lost], s)).toEqual({ bytes: 7, partial: true })
    const html = renderToStaticMarkup(createElement(SizeValue, { worktree: lost, sizes: s }))
    expect(html).toContain('Size unknown')
    expect(html).not.toContain('0 B')
    // The same path on the daemon's machine is not the host's failure.
    const mine = renderToStaticMarkup(
      createElement(SizeValue, { worktree: { host: null, path: '/w/b' }, sizes: s }),
    )
    expect(mine).not.toContain('Size unknown')
  })
})

describe('freedText', () => {
  it('says "at least" when some sizes are unknown, never 0 B for them', () => {
    expect(freedText({ freed_bytes: 2048, unknown_sizes: 0 })).toBe('Freed 2.0 KB.')
    expect(freedText({ freed_bytes: 2048, unknown_sizes: 1 })).toBe(
      'Freed at least 2.0 KB; 1 of unknown size.',
    )
  })
})
