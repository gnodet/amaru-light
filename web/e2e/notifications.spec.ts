// The notification center (issue #295): keyboard, focus and links, a
// behaviour check that `make screenshots` runs with the screenshots.

import { expect, test, type Page } from '@playwright/test'
import { mockApi } from './mock-api'

/** A made-up notification, for the answers a test writes itself. */
const older = {
  subject: 'made-up:2',
  source: 'event:2',
  kind: 'finished',
  severity: 'success',
  title: 'acme/widgets#35 is done',
  description: null,
  ticket_id: 2,
  run_id: null,
  step_id: null,
  cron_job_id: null,
  repo: 'acme/widgets',
  count: 1,
  created_at: '2026-12-01T10:00:00Z',
  updated_at: '2026-12-01T10:00:00Z',
  read_at: null,
  resolved_at: null,
}

const bell = (page: Page) => page.getByRole('button', { name: /^Notifications/ })

for (const [name, viewport] of [
  ['popover', { width: 1440, height: 900 }],
  ['sheet', { width: 390, height: 844 }],
] as const) {
  test(`the ${name} takes the focus, and Escape gives it back to the bell`, async ({ page }) => {
    await page.setViewportSize(viewport)
    await mockApi(page)
    await page.goto('/')
    await expect(bell(page)).toHaveAccessibleName('Notifications, 3 unread')
    await bell(page).focus()
    await page.keyboard.press('Enter')
    const panel = page.getByRole('dialog')
    await expect(panel.getByText('claude-work is not signed in')).toBeVisible()
    await expect.poll(() => panel.evaluate((el) => el.contains(document.activeElement))).toBe(true)
    await page.keyboard.press('Escape')
    await expect(panel).toBeHidden()
    await expect(bell(page)).toBeFocused()
  })
}

test('an item marks itself read, closes the panel and opens what it is about', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await mockApi(page)
  const read = page.waitForRequest(
    (r) => r.method() === 'POST' && r.url().endsWith('/api/notifications/5/read'),
  )
  await page.route('**/api/notifications/5/read', (route) => route.fulfill({ json: {} }))
  await page.goto('/')
  await bell(page).click()
  await page.getByRole('link', { name: /claude-work is not signed in/ }).click()
  await read
  await expect(page.getByRole('dialog')).toBeHidden()
  await expect(page).toHaveURL(/#\/agents\/accounts$/)
})

test('the bell is in the full-screen workflow pages', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await mockApi(page)
  for (const path of ['', '/runs']) {
    await page.goto(`/#/projects/acme/widgets/workflows/review-then-ship${path}`)
    await expect(bell(page)).toBeVisible()
  }
})

test('a failed "Load older" says why', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await mockApi(page)
  await page.route(
    (url) => url.pathname === '/api/notifications',
    async (route) => {
      const url = new URL(route.request().url())
      if (url.searchParams.has('before'))
        return route.fulfill({ status: 500, json: { error: 'database is locked' } })
      const page1 = [{ ...older, id: 2 }]
      return route.fulfill({ json: { notifications: page1, next_before: 2, unread: 1 } })
    },
  )
  await page.goto('/')
  await bell(page).click()
  await page.getByRole('button', { name: 'Load older' }).click()
  await expect(page.getByRole('alert')).toContainText('database is locked')
})
