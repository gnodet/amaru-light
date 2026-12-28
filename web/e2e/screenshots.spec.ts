// Screenshots of the web page for pull requests: `make screenshots`.
// Every API request is answered from fixtures.ts; a request without an
// answer fails the screenshot, so add one when a page needs new data.

import { expect, test, type Page } from '@playwright/test'
import { type Answer, HOSTED_DISK, NOW } from './fixtures'
import { mockApi } from './mock-api'

/** The screens to capture, as hash addresses. Add a screen a change adds or alters. */
const SCREENS: Screen[] = [
  { name: 'tickets', path: '/' },
  // In the fork and upstream in a project you review; upstream for others.
  { name: 'tickets-waiting-you', path: '/#/?waiting_on=you' },
  { name: 'tickets-waiting-others', path: '/#/?waiting_on=others' },
  { name: 'ticket', path: '/#/tickets/1' },
  // Blocked until a workflow approval is answered on the page.
  { name: 'ticket-approval', path: '/#/tickets/9' },
  {
    name: 'ticket-plan',
    path: '/#/tickets/1',
    setup: (page) => page.getByRole('button', { name: 'Plan', exact: true }).click(),
  },
  { name: 'ticket-escalated', path: '/#/tickets/10' },
  { name: 'ticket-fork-review', path: '/#/tickets/6' },
  { name: 'ticket-promotion-approval', path: '/#/tickets/7' },
  { name: 'ticket-promoted', path: '/#/tickets/8' },
  { name: 'ticket-fork-first-switch', path: '/#/tickets/4' },
  // Still in progress on a host that went offline: the warning badge.
  { name: 'ticket-host-offline', path: '/#/tickets/3' },
  // Finished on a host the daemon has not seen since it started.
  { name: 'ticket-host-unknown', path: '/#/tickets/5' },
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
  { name: 'costs', path: '/#/costs' },
  { name: 'costs-project', path: '/#/costs?project=acme/widgets' },
  { name: 'disk', path: '/#/disk' },
  // With remote hosts: one online, with a size it could not measure, and one offline.
  { name: 'disk-hosts', path: '/#/disk', answers: HOSTED_DISK },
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
  { name: 'roles', path: '/#/agents' },
  // Opened on its last tab: the tab list shows it in view, and that more
  // tabs are hidden at its start on narrow screens.
  { name: 'role-profiles', path: '/#/agents/roles/software-architect?tab=profiles' },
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
  /** Answers in place of the fixtures' for the same paths. */
  answers?: Record<string, Answer>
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

for (const screen of SCREENS.filter((s) => !only || only.includes(s.name))) {
  for (const variant of VARIANTS) {
    test(`${screen.name}-${variant.name}`, async ({ page }) => {
      await page.setViewportSize(variant.viewport)
      await page.clock.setFixedTime(NOW)
      await page.addInitScript((theme) => localStorage.setItem('amaru-theme', theme), variant.theme)
      const missing = await mockApi(page, screen.answers)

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
