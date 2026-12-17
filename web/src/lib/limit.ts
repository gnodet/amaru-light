/**
 * Runs at most `max` tasks at once; the others wait their turn, in order.
 * A task whose `signal` aborts while it waits never runs.
 */
export function limiter(max: number) {
  let running = 0
  const waiting: Array<() => void> = []
  // A finished task hands its slot to the next one, so a task started in
  // between cannot take it as well.
  const next = () => {
    while (running < max && waiting.length > 0) {
      running++
      waiting.shift()?.()
    }
  }
  const turn = (signal?: AbortSignal) =>
    new Promise<void>((resolve, reject) => {
      if (signal?.aborted) {
        reject(signal.reason)
        return
      }
      const go = () => {
        signal?.removeEventListener('abort', drop)
        resolve()
      }
      const drop = () => {
        const i = waiting.indexOf(go)
        if (i >= 0) waiting.splice(i, 1)
        reject(signal?.reason)
      }
      waiting.push(go)
      signal?.addEventListener('abort', drop, { once: true })
    })

  return async function run<T>(task: () => Promise<T>, signal?: AbortSignal): Promise<T> {
    if (running < max && waiting.length === 0) running++
    else await turn(signal)
    try {
      return await task()
    } finally {
      running--
      next()
    }
  }
}
