// Made-up daemon answers for the screenshots: no daemon, no credentials and
// no real data. Typed against the API types, so `npm run typecheck` fails
// when they drift from what the daemon sends.

import type {
  AgentOption,
  Account,
  CostBreakdown,
  CostsOverview,
  CostSummary,
  CronJob,
  CronLog,
  Effort,
  EffortSettings,
  Runtime,
  Runtimes,
  Info,
  McpCatalogEntry,
  McpServer,
  Profile,
  Pending,
  Project,
  ProjectEvents,
  Role,
  ResolvedRef,
  Ticket,
  TicketCostView,
  TicketCounts,
  HostView,
  TicketEvent,
  TicketEvents,
  TicketPage,
  TicketState,
  Worktrees,
} from '@/lib/api/types'
import type {
  Mapping,
  Run,
  RunDetail,
  Workflow,
  WorkflowDetail,
  WorkflowVersion,
} from '@/lib/api/workflow-types'
import { TICKET_STATES } from '@/lib/api/types'

/** The clock of every screenshot; the dates below are shortly before it. */
export const NOW = new Date('2026-12-01T12:00:00Z')

const at = (minutesAgo: number) => new Date(NOW.getTime() - minutesAgo * 60_000).toISOString()

const REPO = 'acme/widgets'
/** The project's fork: it works on upstream issues there first, and takes the fork's issues. */
const FORK = 'octo-bot/widgets'

const agent: AgentOption = {
  key: 'claude',
  label: 'claude',
  kind: 'runtime',
  runtime: 'claude',
}

const effort: EffortSettings = {
  default: 'balanced',
  max: 'max',
  triage: 'claude',
  escalate: true,
  risk_paths: ['src/auth/**'],
  agents: { plan: { max: 'claude' }, implement: { max: 'claude' }, review: { max: 'claude' } },
}

const project: Project = {
  repo: REPO,
  fork: FORK,
  jira: null,
  tickets_from: null,
  base_branch: 'main',
  agent: 'claude',
  agent_detail: agent,
  configured_agent: 'claude',
  own_accounts_only: false,
  labels: ['amaru'],
  analyze_label: null,
  assignee: null,
  checks: ['check'],
  self_review: 'adaptive',
  reviewers: ['octocat'],
  plan: 'adaptive',
  effort,
  waiting_for_sign_in: [],
  agent_places: { claude: [{ name: 'local', ready: true }] },
  jira_token_set: false,
  settings: {
    repo: REPO,
    base_branch: 'main',
    fork: FORK,
    promote: 'on_ready',
    branch_prefix: 'amaru/',
    delete_merged_branches: true,
    jira: null,
    tickets_from: null,
    intake: {
      labels: ['amaru'],
      assignee: null,
      skip_labels: [],
      priority_labels: [],
      analyze_label: null,
      fork_issues: true,
    },
    agent: 'claude',
    step_timeout: '45m',
    idle_timeout: '10m',
    checks: [{ name: 'check', run: 'make check', timeout: '30m', remote: false }],
    max_fix_rounds: 3,
    review: {
      self: 'adaptive',
      reviewer_agent: null,
      respond: true,
      reviewers: ['octocat'],
      max_rounds: 5,
      fix_ci: true,
      resolve_threads: true,
      reaction: 'eyes',
      rerequest: true,
      by: 'others',
    },
    plan: 'adaptive',
    effort,
    workspace: {
      keep_blocked: '7d',
      clean: { run: 'cargo clean', timeout: '10m', after: '1h' },
    },
  },
  source: 'web',
  access: {
    checked_at: '2026-12-01T11:40:00Z',
    checks: [
      { id: 'github:repo', label: 'GitHub repository', status: 'ok', detail: REPO },
      { id: 'github:push', label: 'Push access', status: 'ok', detail: `can push to ${REPO}` },
      { id: 'github:bot', label: 'Bot account', status: 'ok', detail: 'amaru-bot' },
    ],
  },
}

/** A project the daemon file declares: its settings are read-only here. */
const FILE_REPO = 'acme/gadgets'
const gadgetsJira = {
  url: 'https://issues.example.org/jira',
  project: 'GADGET',
  token_env: 'JIRA_TOKEN',
  user: 'amaru-bot',
  jql: null,
  comment: true,
}
/** Its Jira refuses the token sent with `jira.user` as Basic auth. */
const fileProject: Project = {
  ...project,
  repo: FILE_REPO,
  jira: `GADGET (${gadgetsJira.url})`,
  jira_token_set: true,
  // Its pull requests are reviewed by you: awaiting review waits for you.
  settings: {
    ...project.settings,
    repo: FILE_REPO,
    jira: gadgetsJira,
    review: { ...project.settings.review, by: 'me' },
  },
  source: 'file',
  access: {
    checked_at: '2026-12-01T09:15:00Z',
    checks: [
      { id: 'github:repo', label: 'GitHub repository', status: 'ok', detail: FILE_REPO },
      {
        id: 'github:push',
        label: 'Push access',
        status: 'ok',
        detail: `can push to ${FILE_REPO}`,
      },
      {
        id: 'jira',
        label: 'Jira GADGET',
        status: 'fail',
        detail:
          'https://issues.example.org/jira/rest/api/2/myself: curl: (22) The requested URL returned error: 403 (if the token is a personal access token, remove jira.user: Jira Server and Data Center take it as a bearer token)',
      },
    ],
  },
}

const TERMINAL: TicketState[] = ['DONE', 'CANCELLED']
const QUIET: TicketState[] = ['QUEUED', 'WAITING', 'AWAITING_REVIEW', 'BLOCKED', ...TERMINAL]

const info: Info = {
  version: '0.0.0-screenshots',
  poll_interval_seconds: 60,
  max_parallel: 2,
  bot_login: 'amaru-bot',
  projects: [project, fileProject],
  agents: { claude: { ready: true, detail: 'signed in', checked_at: at(5) } },
  agent_names: ['claude'],
  agent_options: [agent],
  states: TICKET_STATES.map((name) => ({
    name,
    active: !QUIET.includes(name),
    terminal: TERMINAL.includes(name),
  })),
  daemon: {
    state_dir: '/home/amaru/amaru',
    poll_interval: '60s',
    max_parallel: 2,
    gh: 'gh',
    github_host: 'github.com',
    bot_login: 'amaru-bot',
    web: { enabled: true, listen: '127.0.0.1:8765' },
    guard: {
      enabled: false,
      command: 'amaru-guard',
      config: null,
      inputs: ['issue', 'review'],
      on_error: 'block',
      timeout: '30s',
    },
    wanaku: {
      enabled: true,
      api_url: 'http://127.0.0.1:8080',
      mcp_url: 'http://127.0.0.1:8081',
      ui_port: 8080,
      ui_url: null,
      namespace: 'amaru',
    },
    agents: {
      claude: {
        driver: 'claude',
        command: 'claude',
        args: [],
        env_names: [],
        setup: [],
        instructions: null,
        install: null,
      },
    },
  },
  sources: {
    file: 'amaru.yaml',
    projects: [FILE_REPO],
    runtimes: ['claude'],
    policy: [],
    overridden: [],
    problems: [],
  },
  setup_needed: false,
  wanaku: { ui_port: 8080, ui_url: null },
}

function ticket(
  id: number,
  state: TicketState,
  title: string,
  minutesAgo: number,
  extra: Partial<Ticket> = {},
): Ticket {
  const number = 100 + id
  return {
    id,
    repo: REPO,
    number,
    kind: 'github',
    key: null,
    title,
    body: '',
    origin: 'autonomous',
    goal: 'implement',
    state,
    reason: null,
    branch: `amaru/${number}`,
    base: 'main',
    stacked_on: [],
    worktree: null,
    session_id: null,
    session_agent: 'claude',
    pr_number: null,
    data: { goal: 'implement' },
    fix_rounds: 0,
    review_rounds: 0,
    blocked_at: null,
    blocked_from: null,
    summary: null,
    complete: false,
    self_reviewed: false,
    labels: ['amaru'],
    guard_rejected: null,
    guard_allowed: [],
    review: null,
    checks_skipped_by: null,
    created_at: at(minutesAgo + 30),
    updated_at: at(minutesAgo),
    reference: `${REPO}#${number}`,
    issue_url: `https://github.com/${REPO}/issues/${number}`,
    pr_url: null,
    branch_url: null,
    agent: 'claude',
    answer_on_page: false,
    fork_first: false,
    promote_refusal: null,
    // As `actions::fork_first_refusal`: only a ticket that did not start can switch.
    fork_first_refusal:
      state === 'QUEUED' || state === 'WAITING'
        ? null
        : `it is ${state}: it changes only before it starts`,
    waiting_on: null,
    ...extra,
  }
}

const assessed: Effort = {
  level: 'balanced',
  source: 'triage',
  reasons: ['Touches several modules', 'The settings page has existing tests to follow'],
  plan_needed: true,
}

const escalated: Effort = {
  level: 'max',
  source: 'escalated',
  reasons: ['Lite could not get the checks to pass'],
  escalations: ['balanced'],
}

const PLAN_MD = `## Scope
Add a **Theme** setting to Settings › Appearance: light, dark or follow the
system. It is kept per browser and applied before the first paint.

## Steps
1. Add a \`theme\` field to the settings store, defaulting to \`system\`.
2. Read it in the root layout and set \`data-theme\` on \`<html>\`.
3. Add a segmented control in \`web/src/features/settings/appearance-section.tsx\`.
4. Persist the choice to \`localStorage\` under \`amaru-theme\`.

## Files
- \`web/src/features/settings/appearance-section.tsx\` — the new control.
- \`web/src/lib/theme.ts\` — read, write and the \`prefers-color-scheme\` watcher.

## Risks
- **System** must follow OS changes live: subscribe to
  \`window.matchMedia('(prefers-color-scheme: dark)')\` and unsubscribe on unmount.
- Avoid a flash of the wrong theme: set \`data-theme\` from an inline script
  before React hydrates.`

const tickets: Ticket[] = [
  ticket(1, 'IMPLEMENTING', 'Add a dark mode toggle to the settings page', 2, {
    body: 'The settings page should let people choose light, dark or the system theme.',
    effort: assessed,
    // Stacked on two dependencies, through its integration branch.
    base: 'amaru/101-base',
    stacked_on: [104, 105],
    host: 'build-mac',
  }),
  ticket(2, 'AWAITING_REVIEW', 'Retry failed webhook deliveries', 40, {
    waiting_on: 'others',
    pr_number: 210,
    pr_url: `https://github.com/${REPO}/pull/210`,
    complete: true,
    self_reviewed: true,
  }),
  ticket(3, 'BLOCKED', 'Migrate the build to the new toolchain', 90, {
    reason: 'The checks fail on a test that also fails on main.',
    blocked_from: 'CHECKING',
    blocked_at: at(90),
    // A host that said hello and then went away.
    host: 'spare-linux',
  }),
  ticket(4, 'QUEUED', 'Document the export command', 120),
  ticket(5, 'DONE', 'Fix the pagination of the search results', 600, {
    pr_number: 198,
    pr_url: `https://github.com/${REPO}/pull/198`,
    complete: true,
    // A host the daemon has not seen since it started.
    host: 'old-linux',
  }),
  // Its workflow waits for an approval on this page: no Unblock, no Publish,
  // and guidance waits for the answer.
  ticket(9, 'BLOCKED', 'Ship the new onboarding flow', 30, {
    reason:
      'the workflow waits for an approval: Ship it? The answer is given on the web page: guidance, comments and unblocking do not answer it.',
    blocked_from: 'IMPLEMENTING',
    blocked_at: at(30),
    answer_on_page: true,
  }),
  ticket(10, 'IMPLEMENTING', 'Harden the webhook signature check', 8, {
    body: 'The HMAC check should be constant-time and cover the timestamp.',
    effort: escalated,
  }),
]

// Fork-first tickets, opened from their own pages only: one in review on the
// fork with Promote, one whose upstream drafts wait for approval, one promoted.
const forkTickets: Ticket[] = [
  ticket(6, 'AWAITING_REVIEW', 'Cache the parsed widget manifests', 25, {
    push_to: FORK,
    pr_number: 14,
    pr_url: `https://github.com/${FORK}/pull/14`,
    data: { goal: 'implement', fork_first: true },
    fork_first: true,
    waiting_on: 'you',
    review_rounds: 1,
    self_reviewed: true,
    complete: true,
  }),
  ticket(7, 'BLOCKED', 'Explain the widget sizes in the README', 15, {
    kind: `fork:${FORK}`,
    reference: `${FORK}#107`,
    issue_url: `https://github.com/${FORK}/issues/107`,
    push_to: FORK,
    pr_number: 15,
    pr_url: `https://github.com/${FORK}/pull/15`,
    reason: 'Approve upstream text: waiting for your approval',
    blocked_from: 'IMPLEMENTING',
    blocked_at: at(15),
    answer_on_page: true,
    waiting_on: 'you',
    data: { goal: 'implement', fork_first: true },
    fork_first: true,
    promote_refusal: 'ticket 7 is BLOCKED: it can be promoted while it waits for review',
    fork_first_refusal: `an issue of ${FORK} always works on the fork first`,
    complete: true,
  }),
  ticket(8, 'AWAITING_REVIEW', 'Keep the widget order after a reload', 300, {
    push_to: FORK,
    pr_number: 230,
    pr_url: `https://github.com/${REPO}/pull/230`,
    data: {
      goal: 'implement',
      fork_first: true,
      promotion: { fork_pr: 12, upstream_pr: 230, fork_pr_closed: true },
    },
    fork_first: true,
    waiting_on: 'others',
    review_rounds: 2,
    complete: true,
  }),
]

// Awaiting review upstream in acme/gadgets, whose pull requests you review.
const ownReview = ticket(9, 'AWAITING_REVIEW', 'Show the gadget firmware version', 55, {
  repo: FILE_REPO,
  kind: 'jira',
  key: 'GADGET-109',
  reference: 'GADGET-109',
  issue_url: `${gadgetsJira.url}/browse/GADGET-109`,
  pr_number: 64,
  pr_url: `https://github.com/${FILE_REPO}/pull/64`,
  waiting_on: 'you',
  complete: true,
})

/** The tickets awaiting each side, as `waiting_on=you` and `waiting_on=others` list them. */
const waitingOn = (side: string | null): TicketPage | null => {
  const all = [...tickets, ...forkTickets, ownReview]
  const found = all.filter((t) => t.waiting_on === side)
  return side ? { tickets: found, total: found.length, page: 1, per_page: 50 } : null
}

const hosts: HostView[] = [
  { name: 'build-mac', platform: 'macos-aarch64', online: true, tickets: [1], slots: 2 },
  { name: 'spare-linux', platform: 'linux-x86_64', online: false, tickets: [3], slots: 1 },
]

const counts: TicketCounts = {
  by_state: { IMPLEMENTING: 2, AWAITING_REVIEW: 1, BLOCKED: 2, QUEUED: 1, DONE: 1 },
  total: tickets.length,
  by_agent: { claude: 5 },
  waiting: 3,
  waiting_others: 2,
}

const page: TicketPage = { tickets, total: tickets.length, page: 1, per_page: 50 }

const eventList: TicketEvent[] = [
  { id: 1, at: at(32), kind: 'CLAIMED', payload: { origin: 'autonomous' } },
  { id: 2, at: at(31), kind: 'AGENT_CHOSEN', payload: { agent: 'claude' } },
  {
    id: 900,
    at: at(30),
    kind: 'WAITING_FOR_SLOT',
    payload: {
      state: 'QUEUED',
      holders: ['acme/widgets#57 (PUBLISHING)', 'acme/gadgets#12 (CHECKING)'],
      position: 3,
      waiting: 9,
    },
  },
  { id: 3, at: at(30), kind: 'STATE', payload: { from: 'QUEUED', to: 'PREPARING' } },
  { id: 4, at: at(29), kind: 'STATE', payload: { from: 'PREPARING', to: 'IMPLEMENTING' } },
  {
    id: 5,
    at: at(20),
    kind: 'AGENT_TEXT',
    payload: {
      text: 'I will add a **Theme** field to the settings page, with `light`, `dark` and `system`.',
    },
  },
  {
    id: 6,
    at: at(15),
    kind: 'AGENT_TOOL',
    payload: { tool: 'Edit', input: 'web/src/features/settings/settings-page.tsx' },
  },
  {
    id: 7,
    at: at(2),
    kind: 'AGENT_TURN',
    payload: { exit: 0, turns: 12, cost_usd: 0.42 },
  },
]

/** A ticket's events: the shared list, with `HOST_ASSIGNED` for its own host when it has one. */
function eventsOf(t: Ticket): TicketEvents {
  const assigned: TicketEvent[] = t.host
    ? [{ id: 8, at: at(30), kind: 'HOST_ASSIGNED', payload: { host: t.host } }]
    : []
  // After the wait for a slot, before the ticket starts preparing.
  const events = [...eventList.slice(0, 3), ...assigned, ...eventList.slice(3)]
  return { events, has_more: false }
}

const pending: Pending = { guidance: [], check_skips: [] }

const costs: TicketCostView = {
  summary: {
    total_cost_usd: 0.42,
    total_input_tokens: 48_000,
    total_output_tokens: 6_200,
    total_cache_tokens: 120_000,
    total_turns: 12,
    total_duration_secs: 540,
    session_count: 1,
  },
  sessions: [],
}

/** Made-up totals: `usd` spent over `sessions` sessions. */
const spent = (usd: number, sessions: number): CostSummary => ({
  total_cost_usd: usd,
  total_input_tokens: sessions * 52_000,
  total_output_tokens: sessions * 7_400,
  total_cache_tokens: sessions * 110_000,
  total_turns: sessions * 14,
  total_duration_secs: sessions * 480,
  session_count: sessions,
})

const keyed = (key: string, usd: number, sessions: number): CostBreakdown => ({
  key,
  ...spent(usd, sessions),
})

/** Every project over the last 30 days: a deleted profile and bare runtime turns included. */
const allCosts: CostsOverview = {
  summary: spent(38.4, 64),
  by_project: [keyed(REPO, 24.1, 40), keyed(FILE_REPO, 11.3, 19), keyed('acme/legacy', 3.0, 5)],
  by_profile: [
    {
      profile_id: 'engineer',
      name: 'Engineer',
      role: 'Senior Software Engineer',
      ...spent(21.6, 30),
    },
    { profile_id: 'reviewer', name: 'Reviewer', role: 'Code Reviewer', ...spent(9.2, 22) },
    { profile_id: null, name: null, role: null, ...spent(5.1, 8) },
    { profile_id: 'planner', name: null, role: null, ...spent(2.5, 4) },
  ],
  by_model: [keyed('opus', 27.9, 38), keyed('sonnet', 8.0, 20), keyed('gpt-5', 2.5, 6)],
  by_runtime: [keyed('claude', 35.9, 58), keyed('codex', 2.5, 6)],
}

/** One project over the last 30 days. */
const projectCosts: CostsOverview = {
  summary: spent(24.1, 40),
  by_project: [keyed(REPO, 24.1, 40)],
  by_profile: [
    {
      profile_id: 'engineer',
      name: 'Engineer',
      role: 'Senior Software Engineer',
      ...spent(14.2, 18),
    },
    { profile_id: 'reviewer', name: 'Reviewer', role: 'Code Reviewer', ...spent(6.4, 16) },
    { profile_id: null, name: null, role: null, ...spent(3.5, 6) },
  ],
  by_model: [keyed('opus', 17.6, 24), keyed('sonnet', 6.5, 16)],
  by_runtime: [keyed('claude', 21.6, 36), keyed('codex', 2.5, 4)],
}

const activity: ProjectEvents = {
  events: tickets.slice(0, 3).map((t, i) => ({
    id: 100 + i,
    at: t.updated_at,
    kind: 'STATE',
    payload: { to: t.state },
    ticket_id: t.id,
    reference: t.reference,
    title: t.title,
  })),
  next_before: null,
}

const workflows: Workflow[] = [
  {
    id: 'default',
    repo: '',
    name: 'Default',
    description: 'The built-in pipeline: implement, checks, self review, publish, review.',
    builtin: true,
    archived: false,
    published: 1,
    draft: null,
    created_at: at(60 * 24 * 30),
    updated_at: at(60 * 24 * 30),
  },
  {
    id: 'review-then-ship',
    repo: REPO,
    name: 'Review then ship',
    description: 'Architect plans, implementer builds, a reviewer approves before publishing.',
    builtin: false,
    archived: false,
    published: 3,
    draft: 4,
    created_at: at(60 * 24 * 10),
    updated_at: at(120),
  },
]

const mappings: Mapping[] = [{ label: 'needs-review', workflow_id: 'review-then-ship' }]

// Ticket 1 runs a workflow that waits for an approval.
const run: Run = {
  id: 7,
  ticket_id: 1,
  repo: REPO,
  number: 101,
  title: 'Add a dark mode toggle to the settings page',
  workflow_id: 'review-then-ship',
  workflow_name: 'Review then ship',
  version: 3,
  status: 'suspended',
  error: null,
  started_at: at(40),
  updated_at: at(12),
  finished_at: null,
  current: 'approve',
  waiting: true,
}

const step = (id: number, node: string, status: 'done' | 'waiting', minutesAgo: number) => ({
  id,
  run_id: run.id,
  node,
  visit: 1,
  attempt: 1,
  status,
  outcome: null,
  from_step: null,
  agent: null,
  created_at: at(minutesAgo),
  started_at: at(minutesAgo),
  finished_at: status === 'done' ? at(minutesAgo - 10) : null,
})

const planStep = {
  ...step(1, 'plan', 'done', 40),
  agent: 'profile:architect',
  outcome: {
    kind: 'completed' as const,
    summary:
      'A **Theme** setting in Settings › Appearance: light, dark or system, kept per browser.',
    outputs: { files_touched: 3, breaking: false },
    artifacts: [{ kind: 'document', path: '.amaru/plan.md', description: 'The plan' }],
    assumptions: ['The theme follows the system until it is chosen'],
    files: [],
    questions: [{ text: 'Should the choice sync across devices?', essential: false }],
    handover: null,
    error: null,
  },
}

const runDetail: RunDetail = {
  run,
  graph: {
    start: 'plan',
    nodes: [
      { id: 'plan', name: 'Plan', kind: 'agent' },
      { id: 'approve', name: 'Approve plan', kind: 'human', request: 'approval' },
    ],
    edges: [{ id: 'e1', from: 'plan', to: 'approve' }],
  },
  steps: [planStep, step(2, 'approve', 'waiting', 12)],
  interventions: [
    {
      id: 3,
      run_id: run.id,
      step_id: 2,
      ticket_id: 1,
      repo: REPO,
      number: 101,
      node: 'approve',
      kind: 'approval',
      request: {
        prompt:
          'The plan is ready: a toggle in Settings › Appearance, stored per browser. Approve it to start implementing, or reject it with a comment.',
      },
      status: 'open',
      response: null,
      responded_by: null,
      created_at: at(12),
      responded_at: null,
    },
  ],
}

// Ticket 7 runs the Contributor workflow: its upstream drafts wait for approval.
const promotionRun: Run = {
  ...run,
  id: 9,
  ticket_id: 7,
  number: 107,
  title: 'Explain the widget sizes in the README',
  workflow_id: 'contributor',
  workflow_name: 'Contributor',
  version: 1,
  started_at: at(80),
  updated_at: at(15),
  current: 'approve_promotion',
}

const promotionStep = (
  id: number,
  node: string,
  status: 'done' | 'waiting',
  minutesAgo: number,
) => ({
  ...step(id, node, status, minutesAgo),
  run_id: promotionRun.id,
})

const promotionDetail: RunDetail = {
  run: promotionRun,
  graph: {
    start: 'prepare_upstream',
    nodes: [
      { id: 'prepare_upstream', name: 'Prepare upstream', kind: 'agent' },
      {
        id: 'approve_promotion',
        name: 'Approve upstream text',
        kind: 'human',
        request: 'approval',
        show: [
          'prepare_upstream.pr_body',
          'prepare_upstream.upstream_title',
          'prepare_upstream.upstream_body',
        ],
      },
    ],
    edges: [{ id: 'e1', from: 'prepare_upstream', to: 'approve_promotion' }],
  },
  steps: [
    promotionStep(21, 'prepare_upstream', 'done', 25),
    promotionStep(22, 'approve_promotion', 'waiting', 15),
  ],
  interventions: [
    {
      id: 11,
      run_id: promotionRun.id,
      step_id: 22,
      ticket_id: 7,
      repo: REPO,
      number: 107,
      node: 'approve_promotion',
      kind: 'approval',
      request: {
        prompt:
          'Read the upstream drafts. Approve to open them upstream; reject with a comment to go back to the fork.',
        shown: {
          'prepare_upstream.pr_body':
            'Adds a **Sizes** section to the README: what `small`, `medium` and `large` mean in pixels, and how a widget picks one.',
          'prepare_upstream.upstream_body':
            'The README names the widget sizes but never says what they are. People guess, and pick `large` to be safe.',
          'prepare_upstream.upstream_title': 'Document what the widget sizes mean',
        },
      },
      status: 'open',
      response: null,
      responded_by: null,
      created_at: at(15),
      responded_at: null,
    },
  ],
}

const runsOf: Record<number, Run[]> = {
  [run.ticket_id]: [run],
  [promotionRun.ticket_id]: [promotionRun],
}

const worktrees: Worktrees = {
  worktrees: [
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-101',
      ticket: 1,
      reference: `${REPO}#101`,
      state: 'IMPLEMENTING',
      usage: 'active',
      build: { cleanable: false, cleaned_at: null },
      host: null,
    },
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-98',
      ticket: 4,
      reference: `${REPO}#98`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: { cleanable: true, cleaned_at: null },
      host: null,
    },
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-95',
      ticket: 5,
      reference: `${REPO}#95`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: { cleanable: false, cleaned_at: '2026-12-01T09:00:00Z' },
      host: null,
    },
  ],
  disk: { size_bytes: 500_000_000_000, free_bytes: 320_000_000_000 },
  hosts: [],
}

/** The Disk page with remote hosts: one online, one offline. */
const HOSTED_FAILS = '/Users/dev/amaru/repos/acme/widgets/worktrees/amaru-98-flaky-test'
const hostedWorktrees: Worktrees = {
  worktrees: [
    ...worktrees.worktrees,
    {
      repo: REPO,
      path: '/Users/dev/amaru/repos/acme/widgets/worktrees/amaru-104-dark-mode',
      ticket: 4,
      reference: `${REPO}#104`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: null,
      host: 'studio-mac',
    },
    {
      repo: REPO,
      path: '/Users/dev/amaru/repos/acme/widgets/worktrees/amaru-97-old-fix',
      ticket: null,
      reference: null,
      state: null,
      usage: 'leftover',
      build: null,
      host: 'studio-mac',
    },
    {
      repo: REPO,
      path: HOSTED_FAILS,
      ticket: null,
      reference: null,
      state: null,
      usage: 'leftover',
      build: null,
      host: 'studio-mac',
    },
  ],
  disk: worktrees.disk,
  hosts: [
    {
      name: 'studio-mac',
      available: true,
      disk: { size_bytes: 1_000_000_000_000, free_bytes: 120_000_000_000 },
      error: null,
    },
    { name: 'travel-laptop', available: false, disk: null, error: 'offline' },
  ],
}

/** What the Disk page with hosts gets, besides `ANSWERS`. */
export const HOSTED_DISK: Record<string, Answer> = {
  '/api/worktrees': hostedWorktrees,
  '/api/worktrees/size': (url: URL) =>
    url.searchParams.get('path') === HOSTED_FAILS
      ? new Refused(503, 'host offline: studio-mac: no answer in time')
      : {
          path: url.searchParams.get('path'),
          host: url.searchParams.get('host'),
          bytes: 184_000_000,
        },
}

/** An error answer: the status and the message the daemon sends. */
export class Refused {
  constructor(
    readonly status: number,
    readonly error: string,
  ) {}
}

// Resolve responses for the claim dialog, keyed by the `ref` query param.
const resolveResponses: Record<string, ResolvedRef> = {
  [`${REPO}#200`]: {
    repo: REPO,
    name: `${REPO}#200`,
    kind: 'issue',
    title: 'Improve error handling in the API layer',
    author: 'octocat',
    open: true,
  },
  // The daemon's own pull request: own work, so the selector is hidden.
  [`${REPO}#210`]: {
    repo: REPO,
    name: `${REPO}#210`,
    kind: 'pull_request',
    title: 'Retry failed webhook deliveries',
    author: 'acme-bot',
    open: true,
    own: true,
  },
  // An issue whose own pull request is on the daemon's repository: the selector
  // is hidden and the notice says the daemon will continue it.
  [`${REPO}#211`]: {
    repo: REPO,
    name: `${REPO}#211`,
    kind: 'issue',
    title: 'Back off webhook retries exponentially',
    author: 'octocat',
    open: true,
    existing_prs: [252],
    can_adopt: true,
    own: true,
  },
  // An issue whose existing pull request is external (a fork): a real choice.
  [`${REPO}#201`]: {
    repo: REPO,
    name: `${REPO}#201`,
    kind: 'issue',
    title: 'Add rate limiting to the webhook endpoint',
    author: 'octocat',
    open: true,
    existing_prs: [250],
    can_adopt: true,
    external: true,
  },
  [`${REPO}#202`]: {
    repo: REPO,
    name: `${REPO}#202`,
    kind: 'issue',
    title: 'Document the webhook retry policy',
    author: 'octocat',
    open: true,
    existing_prs: [251],
    can_adopt: true,
    external: true,
    existing_ticket: { id: 7, state: 'BLOCKED', awaiting_mode: 251 },
  },
  // An external pull request whose author forbids maintainer edits: takeover only.
  [`${REPO}#260`]: {
    repo: REPO,
    name: `${REPO}#260`,
    kind: 'pull_request',
    title: 'Fix flaky test in CI',
    author: 'contributor',
    open: true,
    external: true,
    maintainer_can_modify: false,
  },
  // An external pull request whose author allows maintainer edits: babysit too.
  [`${REPO}#261`]: {
    repo: REPO,
    name: `${REPO}#261`,
    kind: 'pull_request',
    title: 'Speed up the webhook signature check',
    author: 'contributor',
    open: true,
    external: true,
    maintainer_can_modify: true,
  },
}

// Roles: a built-in one with two profiles, the role page the issue #436
// screens open on its Profiles tab, and a custom one without profiles.
const role = (id: string, name: string, description: string, builtin: boolean): Role => ({
  id,
  name,
  description,
  builtin,
  responsibilities: [],
  outcomes: [],
  boundaries: [],
  instructions: '',
  guidelines: '',
  principles: '',
  capabilities: [],
  files: 'read_write',
  commands: 'project_checks',
  constraints: [],
  approvals: [],
  evaluation: { quality: [], deliverables: [], review: [], success: [] },
  resources: [],
  mcp_servers: [],
  created_at: '2026-11-02T09:00:00Z',
  updated_at: '2026-11-20T09:00:00Z',
})

const roles: Role[] = [
  role(
    'software-architect',
    'Software Architect',
    'Plans changes that span modules, and checks that they fit the design.',
    true,
  ),
  role('release-manager', 'Release Manager', 'Prepares release notes and checks a branch.', false),
]

const profile = (id: string, name: string, model: string): Profile => ({
  id,
  key: `profile:${id}`,
  name,
  role: 'software-architect',
  role_name: 'Software Architect',
  runtime: 'claude',
  model,
  reasoning_effort: null,
  account: null,
  account_name: null,
  resources: [],
  mcp_servers: [],
  used_by: [],
  created_at: '2026-11-02T09:00:00Z',
  updated_at: '2026-11-20T09:00:00Z',
})

const profiles: Profile[] = [
  profile('planner', 'Planner', 'claude-opus-5-5'),
  profile('planner-lite', 'Planner Lite', 'claude-sonnet-5-5'),
]

// MCP servers: a catalog one tested, a custom one missing its secret, and a disabled one.
const mcpServers: McpServer[] = [
  {
    id: 'context7',
    catalog: 'context7',
    name: 'Context7',
    description: 'Current documentation and code examples for libraries and frameworks.',
    transport: 'http',
    command: '',
    args: [],
    url: 'https://mcp.context7.com/mcp',
    env: {},
    headers: { CONTEXT7_API_KEY: '${CONTEXT7_API_KEY}' },
    docs_url: 'https://github.com/upstash/context7',
    enabled: true,
    last_test: {
      ok: true,
      at: '2026-12-01T11:40:00Z',
      millis: 412,
      tools: ['resolve-library-id', 'query-docs'],
      error: null,
    },
    roles: ['software-architect'],
    used_by: ['role Software Architect'],
    missing_secrets: [],
    gateway: { state: 'available', message: null },
    created_at: '2026-11-20T09:00:00Z',
    updated_at: '2026-11-20T09:00:00Z',
  },
  {
    id: 'widgets-search',
    catalog: null,
    name: 'Widgets search',
    description: 'Searches the widgets knowledge base.',
    transport: 'stdio',
    command: 'npx',
    args: ['-y', '@acme/widgets-search-mcp'],
    url: '',
    env: { WIDGETS_TOKEN: '${WIDGETS_TOKEN}' },
    headers: {},
    docs_url: null,
    enabled: true,
    last_test: null,
    roles: [],
    used_by: ['profile Widgets engineer'],
    missing_secrets: ['WIDGETS_TOKEN'],
    gateway: {
      state: 'unsupported',
      message:
        'Wanaku forwards only HTTP servers: a stdio server reaches no agent while Wanaku is on',
    },
    created_at: '2026-11-25T09:00:00Z',
    updated_at: '2026-11-25T09:00:00Z',
  },
  {
    id: 'fetch',
    catalog: 'fetch',
    name: 'Fetch',
    description: 'Fetches a web page and returns it as Markdown.',
    transport: 'stdio',
    command: 'uvx',
    args: ['mcp-server-fetch'],
    url: '',
    env: {},
    headers: {},
    docs_url: 'https://github.com/modelcontextprotocol/servers/tree/main/src/fetch',
    enabled: false,
    last_test: {
      ok: false,
      at: '2026-11-30T16:00:00Z',
      millis: 20000,
      tools: [],
      error: 'the server did not list its tools: no answer within 20s.',
    },
    roles: [],
    used_by: [],
    missing_secrets: [],
    gateway: { state: 'disabled' },
    created_at: '2026-11-18T09:00:00Z',
    updated_at: '2026-11-30T16:00:00Z',
  },
]

const mcpCatalog: McpCatalogEntry[] = [
  {
    key: 'context7',
    name: 'Context7',
    description: 'Current documentation and code examples for libraries and frameworks.',
    transport: 'http',
    address: 'https://mcp.context7.com/mcp',
    docs_url: 'https://github.com/upstash/context7',
    secrets: [
      { name: 'CONTEXT7_API_KEY', required: false, help: 'Raises the rate limit.', set: true },
    ],
    added: true,
  },
  {
    key: 'github',
    name: 'GitHub',
    description: "Issues, pull requests, code search and Actions through GitHub's remote server.",
    transport: 'http',
    address: 'https://api.githubcopilot.com/mcp/',
    docs_url: 'https://github.com/github/github-mcp-server',
    secrets: [
      {
        name: 'GH_TOKEN',
        required: true,
        help: 'A GitHub token with the scopes the agent needs.',
        set: false,
      },
    ],
    added: false,
  },
  {
    key: 'playwright',
    name: 'Playwright',
    description: 'Drives a browser: open pages, click, fill forms and read what is shown.',
    transport: 'stdio',
    address: 'npx -y @playwright/mcp@latest',
    docs_url: 'https://github.com/microsoft/playwright-mcp',
    secrets: [],
    added: false,
  },
]

// A workflow with a condition step whose "changes" branch uses a CEL
// expression, so the designer's edge drawer shows the CEL editor.
const reviewVersion: WorkflowVersion = {
  workflow_id: 'wf-review',
  version: 1,
  graph: {
    start: 'review',
    nodes: [
      {
        id: 'review',
        name: 'Review',
        kind: 'agent',
        agent: 'claude',
        contract: { objective: 'Review the change and report a verdict.' },
        outputs: [{ name: 'verdict', type: 'text', description: '', required: false, options: [] }],
        position: { x: 0, y: 0 },
      },
      { id: 'approved', name: 'Approved?', kind: 'condition', position: { x: 0, y: 140 } },
      {
        id: 'fix',
        name: 'Fix',
        kind: 'agent',
        agent: 'claude',
        contract: { objective: 'Address the review.' },
        max_visits: 3,
        position: { x: 260, y: 140 },
      },
      { id: 'done', name: 'Done', kind: 'terminal', result: 'success', position: { x: 0, y: 280 } },
    ],
    edges: [
      { id: 'review-approved', from: 'review', to: 'approved' },
      { id: 'approved-fix', from: 'approved', to: 'fix', cel: 'review.verdict == "changes"' },
      { id: 'approved-done', from: 'approved', to: 'done' },
      { id: 'fix-review', from: 'fix', to: 'review' },
    ],
  },
  issues: [],
  note: '',
  created_at: at(1000),
  updated_at: at(10),
  published_at: null,
}

const reviewWorkflow: WorkflowDetail = {
  workflow: {
    id: 'wf-review',
    repo: REPO,
    name: 'Review loop',
    description: 'Review, and loop back to fix when changes are requested.',
    builtin: false,
    archived: false,
    published: null,
    draft: 1,
    created_at: at(1000),
    updated_at: at(10),
  },
  versions: [reviewVersion],
  mappings: [],
}

/** A fixed answer, or one computed from the request URL. */
export type Answer = unknown | ((url: URL) => unknown)

// The "Review then ship" workflow open in the designer: the run's graph as its draft.
const workflowDetail: WorkflowDetail = {
  workflow: workflows[1]!,
  versions: [3, 4].map((version) => ({
    workflow_id: 'review-then-ship',
    version,
    graph: runDetail.graph,
    issues: [],
    note: '',
    created_at: at(60 * 24 * 3),
    updated_at: at(version === 4 ? 2 : 60 * 24 * 3),
    published_at: version === 3 ? at(60 * 24 * 3) : null,
  })),
  mappings: [{ repo: REPO, label: 'needs-review' }],
}

const finishedRun: Run = {
  ...run,
  id: 5,
  ticket_id: 2,
  number: 102,
  title: 'Speed up the search index rebuild',
  status: 'succeeded',
  started_at: at(60 * 26),
  updated_at: at(60 * 24),
  finished_at: at(60 * 24),
  current: 'publish',
  waiting: false,
}

const cronJobs: CronJob[] = [
  {
    id: 1,
    name: 'nightly-clean',
    schedule: '0 3 * * *',
    type: 'shell',
    config: { command: 'amaru clean --older-than 14d', repo: REPO, timeout: 1800 },
    enabled: true,
    created_at: at(60 * 24 * 40),
    updated_at: at(60 * 48),
    last_run: { started_at: at(60 * 6), finished_at: at(60 * 6 - 1), exit_code: 0 },
    next_run: new Date(NOW.getTime() + 17 * 3_600_000).toISOString(),
  },
  {
    id: 2,
    name: 'triage-open-issues',
    schedule: '0 9 * * 1-5',
    type: 'session',
    config: { prompt: 'Review all open issues and suggest priorities.', repo: REPO },
    enabled: true,
    created_at: at(60 * 24 * 20),
    updated_at: at(60 * 24 * 20),
    last_run: { started_at: at(1), finished_at: null, exit_code: null },
    next_run: new Date(NOW.getTime() + 23 * 3_600_000).toISOString(),
  },
  {
    id: 3,
    name: 'backup-state-db',
    schedule: '30 2 * * *',
    type: 'shell',
    config: { command: 'sqlite3 state.db .dump > backup.sql' },
    enabled: false,
    created_at: at(60 * 24 * 60),
    updated_at: at(60 * 24 * 5),
    last_run: null,
    next_run: null,
  },
]

const cronLogs: CronLog[] = [
  {
    id: 12,
    job_id: 1,
    started_at: at(60 * 6),
    finished_at: at(60 * 6 - 1),
    exit_code: 0,
    stdout:
      'Pruning worktrees older than 14 days…\nremoved amaru/88 (merged 19 d ago)\nremoved amaru/91 (closed 15 d ago)\nfreed 1.2 GB',
    stderr: '',
  },
  {
    id: 11,
    job_id: 1,
    started_at: at(60 * 30),
    finished_at: at(60 * 30 - 1),
    exit_code: 0,
    stdout: 'Nothing to prune.',
    stderr: '',
  },
  {
    id: 10,
    job_id: 1,
    started_at: at(60 * 54),
    finished_at: at(60 * 54),
    exit_code: 1,
    stdout: '',
    stderr: 'error: cannot lock worktree amaru/91: it is in use',
  },
]

const runtime = (
  over: Partial<Runtime> & Pick<Runtime, 'name' | 'driver' | 'provider'>,
): Runtime => ({
  command: over.name,
  path: null,
  installed: false,
  version: null,
  install_command: null,
  uninstall_command: null,
  install: null,
  diagnosis: null,
  install_notice: null,
  used_by: { projects: [], profiles: [] },
  config: { args: [], env_names: [], setup: [], instructions: null },
  ...over,
})

const runtimes: Runtimes = {
  configured: [
    runtime({
      name: 'claude',
      driver: 'claude',
      provider: 'Anthropic',
      installed: true,
      version: '2.1.4',
      path: '/usr/local/bin/claude',
      used_by: { projects: [REPO], profiles: [] },
    }),
    runtime({
      name: 'lab',
      driver: 'opencode',
      provider: 'OpenCode',
      source: 'web',
      installed: true,
      version: '2.5.1',
      path: '/home/amaru/.local/bin/opencode',
      config: {
        args: ['--auto'],
        env_names: [],
        setup: [],
        instructions: null,
        endpoint: {
          url: 'http://llm.lab.example:8000/v1',
          key_env: 'LAB_LLM_KEY',
          models: ['qwen3-coder'],
          provider: 'custom',
        },
      },
    }),
  ],
  available: [
    {
      ...runtime({
        name: 'codex',
        driver: 'codex',
        provider: 'OpenAI',
        installed: true,
        version: '0.48.0',
        path: '/usr/local/bin/codex',
      }),
      package: null,
      snippet: 'codex:\n  driver: codex',
    },
    {
      ...runtime({
        name: 'opencode',
        driver: 'opencode',
        provider: 'sst',
        install_command: 'npm i -g opencode-ai',
      }),
      package: 'opencode-ai',
      snippet: 'opencode:\n  driver: opencode',
    },
  ],
}

const signingIn = {
  running: true,
  output: 'Opening https://claude.ai/oauth/authorize?code=…\nPaste code here if prompted >',
  exit: null,
  started_at: NOW.toISOString(),
}

const accounts: Account[] = [
  {
    id: 'claude-work',
    name: 'Claude Work',
    builtin: false,
    driver: 'claude',
    provider: 'Anthropic',
    method: 'browser',
    runtime: 'claude',
    variable: 'CLAUDE_CONFIG_DIR',
    login_command: 'claude auth login',
    key_login_command: null,
    logout_command: null,
    login: signingIn,
    used_by: [],
    projects: [REPO],
    created_at: NOW.toISOString(),
  },
  {
    id: 'default:claude',
    name: 'claude (default sign-in)',
    builtin: true,
    driver: 'claude',
    provider: 'Anthropic',
    method: null,
    runtime: 'claude',
    variable: null,
    login_command: 'claude auth login',
    key_login_command: null,
    logout_command: null,
    login: null,
    used_by: [],
    projects: [],
    created_at: null,
  },
  {
    id: 'claude-x',
    name: 'Claude X',
    builtin: false,
    driver: 'claude',
    provider: 'Anthropic',
    method: 'browser',
    runtime: 'claude',
    variable: 'CLAUDE_CONFIG_DIR',
    login_command: 'claude auth login',
    key_login_command: null,
    logout_command: null,
    login: null,
    used_by: [],
    projects: ['acme/x'],
    created_at: NOW.toISOString(),
  },
]

/** The daemon's answers to POST requests that change nothing, by path. */
export const READS: Record<string, unknown> = {
  '/api/workflows/validate': { valid: true, issues: [] },
}

/** The daemon's answers to GET requests, by path. */
export const ANSWERS: Record<string, Answer> = {
  '/api/info': info,
  '/api/costs': (url: URL) => (url.searchParams.get('project') ? projectCosts : allCosts),
  '/api/tickets': (url: URL) => waitingOn(url.searchParams.get('waiting_on')) ?? page,
  '/api/tickets/counts': counts,
  '/api/hosts': hosts,
  '/api/projects/events': activity,
  [`/api/runs/${run.id}`]: runDetail,
  [`/api/runs/${promotionRun.id}`]: promotionDetail,
  [`/api/runs/${run.id}/steps/1`]: {
    step: planStep,
    attempts: [planStep],
    events: [],
    interventions: [],
  },
  '/api/worktrees': worktrees,
  '/api/worktrees/size': (url: URL) => ({
    path: url.searchParams.get('path'),
    host: null,
    bytes: 184_000_000,
  }),
  '/api/resolve': (url: URL) => {
    const ref = url.searchParams.get('ref') ?? ''
    if (ref === `${FILE_REPO}#7`)
      return new Refused(
        422,
        'https://issues.example.org/jira/rest/api/2/issue/GADGET-7: curl: (22) The requested URL returned error: 403',
      )
    return resolveResponses[ref] ?? { kind: 'issue', title: ref, author: '', open: true }
  },
  '/api/workflows': workflows,
  '/api/runs': (url: URL) => {
    if (url.searchParams.get('waiting') === 'true' || url.searchParams.get('active') === 'true')
      return { runs: [run], total: 1 }
    if (url.searchParams.get('active') === 'false') return { runs: [finishedRun], total: 1 }
    return { runs: [run, finishedRun], total: 2 }
  },
  '/api/workflows/review-then-ship': workflowDetail,
  '/api/workflows/wf-review': reviewWorkflow,
  '/api/cron': cronJobs,
  '/api/runtimes': runtimes,
  '/api/secrets': {
    secrets: [{ name: 'CONTEXT7_API_KEY', set_at: '2026-11-20T09:00:00Z', from_env: false }],
    suggested: [{ name: 'JIRA_TOKEN', in_env: false }],
  },
  '/api/accounts': accounts,
  '/api/mcp-servers': mcpServers,
  ...Object.fromEntries(mcpServers.map((s) => [`/api/mcp-servers/${s.id}`, s])),
  '/api/mcp-catalog': mcpCatalog,
  '/api/roles': roles,
  ...Object.fromEntries(roles.map((r) => [`/api/roles/${r.id}`, r])),
  '/api/profiles': profiles,
  '/api/resources': [],
  '/api/accounts/claude-work/login': signingIn,
  '/api/accounts/claude-work/status': { signed_in: false, detail: 'not signed in' },
  '/api/accounts/default%3Aclaude/status': { signed_in: true, detail: 'signed in' },
  '/api/accounts/claude-x/status': { signed_in: true, detail: 'signed in' },
  ...Object.fromEntries(cronJobs.map((j) => [`/api/cron/${j.id}`, j])),
  '/api/cron/1/logs': cronLogs,
  '/api/projects/workflows': mappings,
  // Each ticket; its events only on the first fetch (limit without after),
  // polling fetches return an empty page.
  ...Object.fromEntries(
    [...tickets, ...forkTickets, ownReview].flatMap((t) => [
      [`/api/tickets/${t.id}`, t],
      [`/api/tickets/${t.id}/pending`, pending],
      [`/api/tickets/${t.id}/plan`, { plan: t.id === 1 ? PLAN_MD : null }],
      [
        `/api/tickets/${t.id}/events`,
        (url: URL) => {
          const noAfter = !url.searchParams.has('after')
          return noAfter ? eventsOf(t) : { events: [], has_more: false }
        },
      ],
      [`/api/costs/tickets/${t.id}`, costs],
      [`/api/tickets/${t.id}/runs`, runsOf[t.id] ?? []],
    ]),
  ),
}
