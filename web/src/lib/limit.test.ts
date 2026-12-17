import { describe, expect, it } from 'vitest'
import { limiter } from './limit'

/** A task that runs until `finish` is called, and counts how many run at once. */
function tasks() {
  let running = 0
  let most = 0
  const finishers: Array<() => void> = []
  const task = () =>
    new Promise<void>((resolve) => {
      running++
      most = Math.max(most, running)
      finishers.push(() => {
        running--
        resolve()
      })
    })
  return { task, finishers, most: () => most, running: () => running }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

describe('limiter', () => {
  it('runs at most max tasks at once, the others in turn', async () => {
    const run = limiter(2)
    const t = tasks()
    const all = Array.from({ length: 5 }, () => run(t.task))
    await settle()
    expect(t.running()).toBe(2)
    while (t.finishers.length) {
      t.finishers.shift()?.()
      await settle()
      expect(t.running()).toBeLessThanOrEqual(2)
    }
    await Promise.all(all)
    expect(t.most()).toBe(2)
  })

  it('never runs a task cancelled while it waits', async () => {
    const run = limiter(1)
    const t = tasks()
    const first = run(t.task)
    const cancel = new AbortController()
    const dropped = run(t.task, cancel.signal)
    const third = run(t.task)
    await settle()
    cancel.abort()
    await expect(dropped).rejects.toBeDefined()
    t.finishers.shift()?.()
    await settle()
    // The third task takes the slot; the cancelled one never started.
    expect(t.running()).toBe(1)
    t.finishers.shift()?.()
    await Promise.all([first, third])
    expect(t.finishers).toHaveLength(0)
    expect(t.most()).toBe(1)
  })
})
