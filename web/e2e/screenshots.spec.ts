// Screenshots of the web page for pull requests: `make screenshots`.
// Every API request is answered from fixtures.ts; a request without an
// answer fails the screenshot, so add one when a page needs new data.

import { expect, test, type Page } from '@playwright/test'
import { ANSWERS, READS, NOW, Refused } from './fixtures'

/** The screens to capture, as hash addresses. Add a screen a change adds or alters. */
const SCREENS: Screen[] = [
  { name: 'tickets', path: '/' },
  { name: 'ticket', path: '/#/tickets/1' },
  {
    name: 'ticket-plan',
    path: '/#/tickets/1',
    setup: (page) => page.getByRole('button', { name: 'Plan', exact: true }).click(),
  },
  { name: 'ticket-escalated', path: '/#/tickets/6' },
  { name: 'discussions', path: '/#/discussions' },
  // The discussion fixture moved to 7: ticket 6 is the escalated one.
  { name: 'discussion', path: '/#/tickets/7' },
  { name: 'new-discussion', path: '/', setup: openDiscussionDialog },
  { name: 'projects', path: '/#/projects' },
  { name: 'project', path: '/#/projects/acme/widgets' },
  { name: 'workflows', path: '/#/projects/acme/widgets/workflows' },
  { name: 'project-settings', path: '/#/projects/acme/widgets/settings' },
  {
    name: 'project-settings-triage',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) => page.locator('#settings-triage').scrollIntoViewIfNeeded(),
  },
  {
    name: 'project-settings-plan',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) => page.locator('#settings-plan').scrollIntoViewIfNeeded(),
  },
  {
    name: 'project-settings-implementation',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) => page.locator('#settings-implementation').scrollIntoViewIfNeeded(),
  },
  {
    name: 'project-settings-review',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) => page.locator('#settings-review').scrollIntoViewIfNeeded(),
  },
  { name: 'project-settings-file', path: '/#/projects/acme/gadgets/settings' },
  // Its Jira refuses the token: the Connection card says why.
  { name: 'project-access-failed', path: '/#/projects/acme/gadgets' },
  {
    name: 'project-wizard',
    path: '/#/projects',
    setup: (page) => page.getByRole('button', { name: 'Add project' }).click(),
  },
  { name: 'designer', path: '/#/projects/acme/widgets/workflows/review-then-ship' },
  { name: 'workflow-runs', path: '/#/projects/acme/widgets/workflows/review-then-ship/runs' },
  { name: 'disk', path: '/#/disk' },
  { name: 'costs', path: '/#/costs' },
  { name: 'costs-project', path: '/#/costs?project=acme/widgets' },
  { name: 'cron', path: '/#/cron' },
  { name: 'cron-job', path: '/#/cron/1' },
  {
    name: 'account-wizard',
    path: '/#/agents/accounts',
    setup: (page) => page.getByRole('button', { name: 'Add account' }).click(),
  },
  {
    name: 'account-sign-in',
    path: '/#/agents/accounts',
    setup: (page) => page.getByRole('button', { name: 'Continue sign-in' }).click(),
  },
  {
    name: 'account-projects',
    path: '/#/agents/accounts',
    setup: (page) => page.getByRole('button', { name: 'Projects' }).first().click(),
  },
  {
    name: 'runtime-wizard',
    path: '/#/agents/runtimes',
    setup: (page) => page.getByRole('button', { name: 'Add runtime' }).first().click(),
  },
  { name: 'runtimes', path: '/#/agents/runtimes' },
  { name: 'mcp-servers', path: '/#/agents/mcp' },
  { name: 'mcp-server', path: '/#/agents/mcp/context7' },
  { name: 'mcp-server-missing-secret', path: '/#/agents/mcp/widgets-search' },
  {
    name: 'mcp-catalog',
    path: '/#/agents/mcp',
    setup: (page) => page.getByRole('button', { name: 'Add from catalog' }).first().click(),
  },
  {
    name: 'mcp-server-dialog',
    path: '/#/agents/mcp',
    setup: async (page) => {
      await page.getByRole('button', { name: 'Add server' }).first().click()
      await page
        .getByLabel('Paste an install line or configuration')
        .fill('GITHUB_TOKEN=ghp_made_up npx -y @acme/widgets-search-mcp')
      await page.getByRole('button', { name: 'Fill in the form' }).click()
    },
  },
  { name: 'run', path: '/#/tickets/1/runs/7' },
  { name: 'run-step', path: '/#/tickets/1/runs/7?node=plan' },
  {
    name: 'claim-issue',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#200'),
  },
  {
    name: 'claim-adopt',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#210'),
  },
  {
    name: 'claim-adopt-issue',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#211'),
  },
  {
    name: 'claim-existing-pr',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#201'),
  },
  {
    name: 'claim-awaiting-mode',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#202'),
  },
  {
    name: 'claim-external',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#260'),
  },
  {
    name: 'claim-resolve-error',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/gadgets#7'),
  },
  {
    name: 'claim-external-edits',
    path: '/',
    setup: (page) => openClaimDialog(page, 'acme/widgets#261'),
  },
  {
    name: 'workflow-condition-edge',
    path: '/#/projects/acme/widgets/workflows/wf-review',
    setup: openConditionEdge,
  },
]

interface Screen {
  name: string
  path: string
  setup?: (page: Page) => Promise<void>
}

const VARIANTS = [
  { name: 'light', theme: 'light', viewport: { width: 1440, height: 900 } },
  { name: 'dark', theme: 'dark', viewport: { width: 1440, height: 900 } },
  { name: 'mobile', theme: 'light', viewport: { width: 390, height: 844 } },
]

/** `SCREENS=tickets,ticket` limits the run to those screens. */
const only = process.env.SCREENS?.split(',').filter(Boolean)
const unknown = only?.filter((name) => !SCREENS.some((s) => s.name === name)) ?? []
if (unknown.length) {
  throw new Error(`Unknown screens: ${unknown.join(', ')}; the screens are in SCREENS.`)
}

/** Answer the page's API requests and return the paths no fixture answers. */
async function mockApi(page: Page): Promise<Set<string>> {
  const missing = new Set<string>()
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
    if (!(url.pathname in ANSWERS)) {
      missing.add(url.pathname)
      return route.fulfill({ status: 404, json: { error: 'No fixture.' } })
    }
    const answer = ANSWERS[url.pathname]
    const json: unknown = typeof answer === 'function' ? answer(url) : answer
    if (json instanceof Refused)
      return route.fulfill({ status: json.status, json: { error: json.error } })
    return route.fulfill({ json })
  })
  return missing
}

async function openClaimDialog(page: Page, reference: string) {
  await page.getByRole('button', { name: 'Claim work' }).click()
  await page.getByPlaceholder('owner/name#42').fill(reference)
  await page.waitForResponse((r) => r.url().includes('/api/resolve'))
  await page.waitForLoadState('networkidle')
}

/** Open the drawer of the condition branch that uses a CEL expression. */
async function openConditionEdge(page: Page) {
  // The condition's branches fan out from one point, so their click targets
  // overlap; dispatch a bubbling click straight at the CEL edge's path, which
  // React Flow's root listener turns into an edge selection, free of geometry.
  await page.locator('.react-flow__edge[data-id="approved-fix"]').waitFor({ state: 'attached' })
  await page.evaluate(() => {
    const edge = document.querySelector('.react-flow__edge[data-id="approved-fix"]')
    const target = edge?.querySelector('.react-flow__edge-interaction') ?? edge
    target?.dispatchEvent(
      new MouseEvent('click', { bubbles: true, cancelable: true, view: window }),
    )
  })
  // The CEL editor, which only this branch (not the default one) shows.
  await page.getByRole('textbox', { name: 'CEL expression' }).waitFor()
}

async function openDiscussionDialog(page: Page) {
  await page.getByRole('button', { name: 'New discussion' }).click()
  await page.getByLabel('Title').fill('How should we shape the plugin API?')
  await page.waitForLoadState('networkidle')
}

for (const screen of SCREENS.filter((s) => !only || only.includes(s.name))) {
  for (const variant of VARIANTS) {
    test(`${screen.name}-${variant.name}`, async ({ page }) => {
      await page.setViewportSize(variant.viewport)
      await page.clock.setFixedTime(NOW)
      await page.addInitScript((theme) => localStorage.setItem('amaru-theme', theme), variant.theme)
      const missing = await mockApi(page)

      await page.goto(screen.path)
      await page.waitForLoadState('networkidle')
      await page.evaluate(() => document.fonts.ready)

      if (screen.setup) await screen.setup(page)

      // Grow the window to the whole page, rather than a full-page capture,
      // so that the sidebar, as tall as the window, reaches the bottom.
      const height = await page.evaluate(() => document.documentElement.scrollHeight)
      await page.setViewportSize({
        ...variant.viewport,
        height: Math.max(variant.viewport.height, height),
      })
      // Let the page lay itself out again at the new size.
      await page.evaluate(
        () =>
          new Promise((done) =>
            requestAnimationFrame(() => requestAnimationFrame(() => done(null))),
          ),
      )
      await page.screenshot({
        path: `screenshots/${screen.name}-${variant.name}.png`,
        animations: 'disabled',
      })
      expect([...missing], 'API requests without a fixture in e2e/fixtures.ts').toEqual([])
    })
  }
}
