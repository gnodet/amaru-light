// Screenshots of the web page for pull requests: `make screenshots`.
// Every API request is answered from fixtures.ts; a request without an
// answer fails the screenshot, so add one when a page needs new data.

import { expect, test, type Page } from '@playwright/test'
import { type Answer, HOSTED_DISK, NOW } from './fixtures'
import { mockApi } from './mock-api'

/** The screens to capture, as hash addresses. Add a screen a change adds or alters. */
const SCREENS: Screen[] = [
  { name: 'tickets', path: '/' },
  {
    name: 'tickets-state-filter',
    path: '/#/?state=BLOCKED,IMPLEMENTING',
    setup: (page) => page.getByRole('button', { name: 'State: Custom: 2 states' }).click(),
  },
  // In the fork and upstream in a project you review; upstream for others.
  { name: 'tickets-waiting-you', path: '/#/?waiting_on=you' },
  { name: 'tickets-waiting-others', path: '/#/?waiting_on=others' },
  { name: 'ticket', path: '/#/tickets/1' },
  // The ticket's Effort block, with its plan unfolded.
  {
    name: 'ticket-effort',
    path: '/#/tickets/1',
    setup: (page) => page.getByRole('button', { name: 'Plan', exact: true }).click(),
  },
  // Blocked until a workflow approval is answered on the page.
  { name: 'ticket-approval', path: '/#/tickets/6' },
  // Blocked until a person chooses babysit or takeover.
  { name: 'ticket-awaiting-mode', path: '/#/tickets/9' },
  { name: 'ticket-feedback', path: '/#/tickets/7', setup: findCutFeedback },
  // Approved at an older commit, with notes a person decides about.
  { name: 'ticket-approved', path: '/#/tickets/2' },
  {
    name: 'ticket-follow-up-issue',
    path: '/#/tickets/2',
    setup: (page) => page.getByRole('button', { name: 'Create issue' }).click(),
  },
  { name: 'ticket-waiting-for-slot', path: '/#/tickets/8' },
  { name: 'ticket-resting-after-errors', path: '/#/tickets/10' },
  { name: 'ticket-held-review', path: '/#/tickets/11' },
  { name: 'ticket-waiting-for-reviewers', path: '/#/tickets/13' },
  { name: 'reviews', path: '/#/reviews' },
  { name: 'project-reviews', path: '/#/projects/acme/widgets/reviews' },
  // A review in its third round, with the Adopt button.
  { name: 'ticket-review-rounds', path: '/#/tickets/14' },
  {
    name: 'ticket-review-adopt',
    path: '/#/tickets/14',
    setup: (page) => page.getByRole('button', { name: 'Adopt' }).click(),
  },
  // A review that ended when ticket 16 adopted its pull request, and ticket 16.
  { name: 'ticket-review-adopted', path: '/#/tickets/15' },
  { name: 'ticket-adopted-from-review', path: '/#/tickets/16' },
  { name: 'discussions', path: '/#/discussions' },
  { name: 'discussion', path: '/#/tickets/12' },
  { name: 'new-discussion', path: '/', setup: openDiscussionDialog },
  { name: 'ticket-fork-review', path: '/#/tickets/14' },
  { name: 'ticket-promotion-approval', path: '/#/tickets/15' },
  { name: 'ticket-promoted', path: '/#/tickets/16' },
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
    name: 'project-settings-pr-review',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) =>
      page.getByRole('switch', { name: 'Approve or request changes' }).scrollIntoViewIfNeeded(),
  },
  {
    name: 'project-settings-backport',
    path: '/#/projects/acme/widgets/settings',
    setup: (page) => page.getByRole('textbox', { name: 'Label prefix' }).scrollIntoViewIfNeeded(),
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
  { name: 'notifications', path: '/', setup: openNotifications },
  {
    name: 'notifications-errors',
    path: '/',
    setup: async (page) => {
      await openNotifications(page)
      await page.getByRole('radio', { name: 'Errors' }).click()
      await page.getByRole('link', { name: 'Cron job nightly-clean failed' }).waitFor()
    },
  },
  {
    name: 'notifications-workflow',
    path: '/#/projects/acme/widgets/workflows/review-then-ship',
    setup: openNotifications,
  },
  { name: 'insights', path: '/#/insights' },
  { name: 'insights-stops', path: '/#/insights?tab=stops' },
  { name: 'insights-cost', path: '/#/insights?tab=cost' },
  { name: 'costs', path: '/#/costs' },
  { name: 'costs-project', path: '/#/costs?project=acme/widgets' },
  { name: 'disk', path: '/#/disk' },
  // The daemon file still declares what the database holds.
  { name: 'settings', path: '/#/settings' },
  // With remote hosts: one online, with a size it could not measure, and one offline.
  { name: 'disk-hosts', path: '/#/disk', answers: HOSTED_DISK },
  // Freeing build output on both machines: the dialog names each one's machine.
  {
    name: 'disk-hosts-free-build',
    path: '/#/disk',
    answers: HOSTED_DISK,
    setup: (page) => page.getByRole('button', { name: /^Free 2 build outputs/ }).click(),
  },
  // The policy card with the pause switched on, before it is saved.
  {
    name: 'settings-pause',
    path: '/#/settings',
    setup: (page) => page.getByRole('switch', { name: 'Pause' }).click(),
  },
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
  { name: 'plugins', path: '/#/plugins' },
  { name: 'plugins-browse', path: '/#/plugins?tab=browse' },
  { name: 'plugins-marketplaces', path: '/#/plugins?tab=marketplaces' },
  {
    name: 'plugin-install',
    path: '/#/plugins?tab=browse',
    setup: async (page) => {
      await page.getByRole('button', { name: 'Install Post to chat' }).click()
      await page.getByRole('textbox', { name: 'CHAT_TOKEN' }).fill('made-up-value')
    },
  },
  { name: 'plugin-marketplace-add', path: '/#/plugins', setup: previewMarketplace },
  {
    name: 'workflow-plugin-step',
    path: '/#/projects/acme/widgets/workflows/ship-and-tell',
    setup: openPluginStep,
  },
  { name: 'run-plugin-step', path: '/#/tickets/1/runs/8?node=preview' },
  { name: 'mcp-servers', path: '/#/mcp' },
  { name: 'mcp-tools', path: '/#/mcp/tools' },
  {
    name: 'mcp-tool',
    path: '/#/mcp/tools',
    setup: (page) => page.getByRole('button', { name: /^query-docs/ }).click(),
  },
  { name: 'mcp-resources', path: '/#/mcp/resources' },
  { name: 'mcp-prompts', path: '/#/mcp/prompts' },
  {
    name: 'mcp-forwards',
    path: '/#/mcp/forwards',
    setup: (page) => page.getByRole('button', { name: 'Actions of widgets-docs' }).click(),
  },
  {
    name: 'mcp-forward-dialog',
    path: '/#/mcp/forwards',
    setup: (page) => page.getByRole('button', { name: 'Add forward' }).click(),
  },
  { name: 'mcp-server', path: '/#/mcp/servers/context7' },
  { name: 'mcp-server-missing-secret', path: '/#/mcp/servers/widgets-search' },
  {
    name: 'mcp-catalog',
    path: '/#/mcp',
    setup: (page) => page.getByRole('button', { name: 'Add from catalog' }).first().click(),
  },
  {
    name: 'mcp-server-dialog',
    path: '/#/mcp',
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
    name: 'workflow-report-build-step',
    path: '/#/projects/acme/widgets/workflows/report-nightly',
    setup: openReportStep,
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
  /** Answers in place of the fixtures' for the same paths. */
  answers?: Record<string, Answer>
}

const VARIANTS = [
  { name: 'light', theme: 'light', viewport: { width: 1440, height: 900 } },
  { name: 'dark', theme: 'dark', viewport: { width: 1440, height: 900 } },
  { name: 'mobile', theme: 'light', viewport: { width: 390, height: 844 } },
]

/** `SCREENS=tickets,ticket` limits the run to those screens; unset or empty means all. */
const only = (process.env.SCREENS ?? '').split(',').filter(Boolean)
const unknown = only.filter((name) => !SCREENS.some((s) => s.name === name))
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

/** Open the notification center, a popover or on a narrow screen a sheet. */
async function openNotifications(page: Page) {
  await page.getByRole('button', { name: /^Notifications/ }).click()
  await page
    .getByRole('dialog', { name: 'Notifications' })
    .getByText('acme/widgets#42 waits for an approval')
    .waitFor()
}

/** Open the drawer of the implement step. */
async function openImplementStep(page: Page) {
  await page.locator('.react-flow__node[data-id="fix"]').click()
  await page.getByRole('textbox', { name: 'Scope' }).waitFor()
}

/** Look at a repository before it is added as a marketplace. */
async function previewMarketplace(page: Page) {
  await page.getByRole('button', { name: 'Add marketplace' }).click()
  await page.getByRole('textbox', { name: 'GitHub repository' }).fill('acme/amaru-plugins')
  await page.getByRole('button', { name: 'Read its index' }).click()
  await page.getByText('Found an index with 2 plugins').waitFor()
}

/** Open the drawer of a plugin step, with the settings the plugin declares. */
async function openPluginStep(page: Page) {
  // On a phone, the list of steps to add covers this one.
  await page.locator('.react-flow__node[data-id="preview"]').dispatchEvent('click')
  await page.getByRole('combobox', { name: 'environment' }).waitFor()
}

/** Open the drawer of a review step that names its reviewer. */
async function openReviewStep(page: Page) {
  await page.locator('.react-flow__node[data-id="security"]').click()
  await page.getByRole('combobox', { name: 'Reviewer of the step' }).waitFor()
}

async function openReportStep(page: Page) {
  await page.locator('.react-flow__node[data-id="report"]').click()
  await page.getByRole('textbox', { name: 'Labels of the issue' }).waitFor()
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

async function openDiscussionDialog(page: Page) {
  await page.getByRole('button', { name: 'New discussion' }).click()
  await page.getByLabel('Title').fill('How should we shape the plugin API?')
  await page.waitForLoadState('networkidle')
}

for (const screen of SCREENS.filter((s) => !only.length || only.includes(s.name))) {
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
