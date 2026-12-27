// Screenshots of the web page for pull requests: `make screenshots`.
// Every API request is answered from fixtures.ts; a request without an
// answer fails the screenshot, so add one when a page needs new data.

import { expect, test, type Page } from '@playwright/test'
import { NOW } from './fixtures'
import { mockApi } from './mock-api'

/** The screens to capture, as hash addresses. Add a screen a change adds or alters. */
const SCREENS: Screen[] = [
  { name: 'tickets', path: '/' },
  { name: 'ticket', path: '/#/tickets/1' },
  // Blocked until a workflow approval is answered on the page.
  { name: 'ticket-approval', path: '/#/tickets/6' },
  // Blocked until a person chooses babysit or takeover.
  { name: 'ticket-awaiting-mode', path: '/#/tickets/9' },
  { name: 'ticket-feedback', path: '/#/tickets/7', setup: findCutFeedback },
  { name: 'ticket-waiting-for-slot', path: '/#/tickets/8' },
  { name: 'ticket-resting-after-errors', path: '/#/tickets/10' },
  { name: 'projects', path: '/#/projects' },
  { name: 'project', path: '/#/projects/acme/widgets' },
  { name: 'workflows', path: '/#/projects/acme/widgets/workflows' },
  { name: 'project-settings', path: '/#/projects/acme/widgets/settings' },
  {
    name: 'project-settings-pr-review',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) =>
      page.getByRole('switch', { name: 'Approve or request changes' }).scrollIntoViewIfNeeded(),
  },
  {
    name: 'project-settings-leave',
    path: '/#/projects/acme/widgets/settings',
    setup: leaveUnsavedSettings,
  },
  // Its plan goes by the effort, and it takes its tickets from Jira.
  {
    name: 'project-settings-effort',
    path: '/#/projects/acme/gadgets/settings',
    setup: (page) =>
      page
        .getByRole('switch', { name: 'Raise the effort when a ticket struggles' })
        .scrollIntoViewIfNeeded(),
  },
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
  // The daemon file still declares what the database holds.
  { name: 'settings', path: '/#/settings' },
  { name: 'cron', path: '/#/cron' },
  { name: 'cron-job', path: '/#/cron/1' },
  { name: 'accounts', path: '/#/agents/accounts' },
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
  {
    name: 'runtime-rename',
    path: '/#/agents/runtimes',
    setup: (page) => page.getByRole('button', { name: 'Rename' }).first().click(),
  },
  { name: 'roles', path: '/#/agents' },
  { name: 'profiles', path: '/#/agents/profiles' },
  // Opened on its last tab: the tab list shows it in view, and that more
  // tabs are hidden at its start on narrow screens.
  { name: 'role-profiles', path: '/#/agents/roles/software-architect?tab=profiles' },
  {
    name: 'profile-account',
    path: '/#/agents/roles/software-architect?tab=profiles',
    setup: chooseAccount,
  },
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
  {
    name: 'ticket-description',
    path: '/',
    setup: async (page) => {
      await page.getByText('Add a dark mode toggle').first().hover()
      await page.getByText('Acceptance criteria').waitFor()
    },
  },
  // The notification center: a popover, and a sheet on small screens.
  { name: 'notifications', path: '/', setup: (page) => openNotifications(page) },
  {
    name: 'notifications-errors',
    path: '/',
    setup: async (page) => {
      await openNotifications(page)
      await page.getByRole('radio', { name: 'Errors' }).click()
      await page.getByText('Cron job nightly-clean failed').waitFor()
    },
  },
  {
    name: 'notifications-empty-filter',
    path: '/',
    setup: async (page) => {
      await page.route(
        (url) =>
          url.pathname === '/api/notifications' && url.searchParams.get('filter') === 'activity',
        (route) => route.fulfill({ json: { notifications: [], next_before: null, unread: 2 } }),
      )
      await openNotifications(page)
      await page.getByRole('radio', { name: 'Activity' }).click()
      await page.getByText('No activity yet').waitFor()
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
    name: 'claim-review',
    path: '/',
    setup: async (page) => {
      await openClaimDialog(page, 'acme/widgets#260')
      await page.getByRole('switch', { name: 'Review only' }).click()
    },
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
  {
    name: 'workflow-implement-step',
    path: '/#/projects/acme/widgets/workflows/wf-review',
    setup: openImplementStep,
  },
  {
    name: 'workflow-review-step',
    path: '/#/projects/acme/widgets/workflows/pr-security',
    setup: openReviewStep,
  },
  {
    name: 'workflow-assignment',
    path: '/#/projects/acme/widgets/workflows',
    setup: changeAssignment,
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
async function openClaimDialog(page: Page, reference: string) {
  await page.getByRole('button', { name: 'Claim work' }).click()
  await page.getByPlaceholder('owner/name#42').fill(reference)
  await page.waitForResponse((r) => r.url().includes('/api/resolve'))
  await page.waitForLoadState('networkidle')
}

/** Open the notification center from the bell. */
async function openNotifications(page: Page) {
  await page.getByRole('button', { name: /^Notifications/ }).click()
  await page.getByText('claude-work is not signed in').waitFor()
}

/**
 * Change a setting and leave the page: the dialog that asks first has a role, a
 * name and the focus, so that keyboard and screen reader users reach it.
 */
async function leaveUnsavedSettings(page: Page) {
  await page.getByRole('switch').first().click()
  // On a narrow screen the links are in a drawer.
  const menu = page.getByRole('button', { name: 'Open navigation' })
  if (await menu.isVisible()) await menu.click()
  await page.getByRole('link', { name: 'Tickets' }).first().click()
  const dialog = page.getByRole('alertdialog', { name: 'Leave without saving?' })
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Stay' })).toBeFocused()
}

/** Open the drawer of the implement step. */
async function openImplementStep(page: Page) {
  await page.locator('.react-flow__node[data-id="fix"]').click()
  await page.getByRole('textbox', { name: 'Scope' }).waitFor()
}

/** Open the drawer of a review step that names its reviewer. */
async function openReviewStep(page: Page) {
  await page.locator('.react-flow__node[data-id="security"]').click()
  await page.getByRole('combobox', { name: 'Reviewer of the step' }).waitFor()
}

/** Edit a profile, whose accounts each say who they are signed in as. */
async function chooseAccount(page: Page) {
  await page.getByRole('button', { name: 'Edit' }).first().click()
  await page.getByRole('combobox', { name: 'Account' }).click()
  await page.getByRole('option', { name: 'person@example.com' }).first().waitFor()
}

/** Only the comments that do not fit offer to show the rest, code included. */
async function findCutFeedback(page: Page) {
  await expect(page.getByRole('button', { name: 'Show all' })).toHaveCount(2)
}

/** Add a row to the assignment, which then offers to save. */
async function changeAssignment(page: Page) {
  const reviews = page.getByRole('region', { name: 'Pull requests to review' })
  await reviews.getByRole('button', { name: 'Add a label' }).click()
  await reviews.getByPlaceholder('label').last().fill('docs')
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
