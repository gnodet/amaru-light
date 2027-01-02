import { describe, expect, it } from 'vitest'
import type { Worktree } from '@/lib/api/types'
import { bySize, cleanable, measuring, progress, type Sizes, total, upTo } from './sizes'

const wt = (path: string): Worktree => ({
  repo: 'acme/widgets',
  path,
  ticket: null,
  reference: null,
  state: null,
  usage: 'leftover',
  build: null,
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
