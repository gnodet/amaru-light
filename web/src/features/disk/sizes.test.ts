import { describe, expect, it } from 'vitest'
import type { Worktree } from '@/lib/api/types'
import { bySize, measuring, type Sizes, total } from './sizes'

const wt = (path: string): Worktree => ({
  repo: 'acme/widgets',
  path,
  ticket: null,
  reference: null,
  state: null,
  usage: 'leftover',
})

const sizes = (
  bytes: Record<string, number>,
  pending: string[] = [],
  failed: string[] = [],
): Sizes => ({
  bytes: new Map(Object.entries(bytes)),
  pending: new Set(pending),
  failed: new Set(failed),
})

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

  it('counts a size being measured again as not known yet', () => {
    expect(total([wt('a')], sizes({ a: 5 }, ['a']))).toEqual({ bytes: 5, partial: true })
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
})
