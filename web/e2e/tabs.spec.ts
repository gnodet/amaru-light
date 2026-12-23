// The tab list keeps the selected tab in view (issue #436): a behaviour
// check that `make screenshots` runs with the screenshots.

import { expect, test, type Page } from '@playwright/test'
import { mockApi } from './mock-api'

/** The selected tab's edges and the visible part of its list, in window pixels. */
function placement(page: Page, list: string) {
  return page.getByRole('tablist', { name: list }).evaluate((el) => {
    const tab = el.querySelector('[role="tab"][data-state="active"]')
    const box = el.getBoundingClientRect()
    const rect = tab?.getBoundingClientRect()
    return {
      inView: Boolean(rect && rect.left >= box.left - 1 && rect.right <= box.right + 1),
      scrollLeft: el.scrollLeft,
    }
  })
}

test.describe('tab list', () => {
  test.beforeEach(async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await mockApi(page)
  })

  test('opens on a tab past the edge with that tab in view', async ({ page }) => {
    await page.goto('/#/agents/roles/software-architect?tab=profiles')
    await expect(page.getByRole('tab', { name: /Profiles/ })).toHaveAttribute(
      'data-state',
      'active',
    )
    await expect.poll(() => placement(page, 'Role')).toMatchObject({ inView: true })
    expect((await placement(page, 'Role')).scrollLeft).toBeGreaterThan(0)
  })

  test('brings the selected tab back into view when the window narrows', async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await page.goto('/#/agents/roles/software-architect?tab=profiles')
    await expect.poll(() => placement(page, 'Role')).toEqual({ inView: true, scrollLeft: 0 })
    await page.setViewportSize({ width: 390, height: 844 })
    await expect.poll(() => placement(page, 'Role')).toMatchObject({ inView: true })
  })

  // The router restores scroll positions by element: the Role list's
  // position must not land on the Agents list after leaving the page.
  for (const how of ['breadcrumb', 'address', 'hand scroll then breadcrumb'] as const) {
    test(`keeps the selected tab in view after leaving a scrolled list by ${how}`, async ({
      page,
    }) => {
      await page.goto('/#/agents/roles/software-architect?tab=profiles')
      await expect.poll(() => placement(page, 'Role')).toMatchObject({ inView: true })
      if (how === 'hand scroll then breadcrumb') {
        // A scroll the router records: back to the start, then part way.
        const list = page.getByRole('tablist', { name: 'Role' })
        await list.evaluate((el) => (el.scrollLeft = 0))
        await list.evaluate((el) => (el.scrollLeft = el.scrollWidth))
        await page.evaluate(() => new Promise((done) => setTimeout(done, 100)))
      }
      if (how !== 'address') {
        await page
          .getByRole('navigation', { name: 'Breadcrumb' })
          .getByRole('link', { name: 'Agents' })
          .click()
      } else {
        await page.evaluate(() => (location.hash = '#/agents'))
      }
      await expect(page.getByRole('tab', { name: 'Roles' })).toHaveAttribute('data-state', 'active')
      // Let the router finish restoring before reading the position.
      await page.waitForLoadState('networkidle')
      await page.evaluate(() => new Promise((done) => setTimeout(done, 300)))
      expect(await placement(page, 'Agents')).toEqual({ inView: true, scrollLeft: 0 })
    })
  }
})
