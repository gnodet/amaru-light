// Answers every API request of a page from fixtures.ts, for the specs in e2e/.

import type { Page } from '@playwright/test'
import { type Answer, ANSWERS, READS, Refused } from './fixtures'

/** Runs in the page: `/api/live` greets and stays open, with no news. A
 *  routed answer always ends, and the page would show that it is not live. */
function keepStreamOpen() {
  const real = window.fetch
  window.fetch = async (input, init) => {
    if (input !== '/api/live') return real(input, init)
    const hello = 'event: hello\nid: 1-0\ndata: {}\n\n'
    const body = new ReadableStream({
      start: (stream) => stream.enqueue(new TextEncoder().encode(hello)),
    })
    return new Response(body, { headers: { 'Content-Type': 'text/event-stream' } })
  }
}

/**
 * Route the page's API requests to the fixtures, with `answers` in place of
 * those for the same paths; returns the requests without one.
 */
export async function mockApi(
  page: Page,
  answers: Record<string, Answer> = {},
): Promise<Set<string>> {
  const all = { ...ANSWERS, ...answers }
  const missing = new Set<string>()
  await page.addInitScript(keepStreamOpen)
  await page.route('**/api/**', async (route) => {
    const url = new URL(route.request().url())
    // Checks that only read, sent as POST for their body.
    if (route.request().method() === 'POST' && url.pathname in READS) {
      return route.fulfill({ json: READS[url.pathname] })
    }
    if (route.request().method() !== 'GET') {
      missing.add(`${route.request().method()} ${url.pathname}`)
      return route.fulfill({ status: 405, json: { error: 'Not in a screenshot.' } })
    }
    if (!(url.pathname in all)) {
      missing.add(url.pathname)
      return route.fulfill({ status: 404, json: { error: 'No fixture.' } })
    }
    const answer = all[url.pathname]
    const json: unknown = typeof answer === 'function' ? answer(url) : answer
    if (json instanceof Refused)
      return route.fulfill({ status: json.status, json: { error: json.error } })
    return route.fulfill({ json })
  })
  return missing
}
