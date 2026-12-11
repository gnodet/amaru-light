// Made-up daemon answers for the screenshots: no daemon, no credentials and
// no real data. Typed against the API types, so `npm run typecheck` fails
// when they drift from what the daemon sends.

import type {
  AgentOption,
  Info,
  Pending,
  Project,
  ProjectEvents,
  ResolvedRef,
  Ticket,
  TicketCostView,
  TicketCounts,
  TicketEvent,
  TicketEvents,
  TicketPage,
  TicketState,
  Worktrees,
} from '@/lib/api/types'
import type { RunList } from '@/lib/api/workflow-types'
import { TICKET_STATES } from '@/lib/api/types'

/** The clock of every screenshot; the dates below are shortly before it. */
export const NOW = new Date('2026-12-01T12:00:00Z')

const at = (minutesAgo: number) => new Date(NOW.getTime() - minutesAgo * 60_000).toISOString()

const REPO = 'acme/widgets'

const agent: AgentOption = {
  key: 'claude',
  label: 'claude',
  kind: 'runtime',
  runtime: 'claude',
}

const project: Project = {
  repo: REPO,
  fork: null,
  jira: null,
  tickets_from: null,
  base_branch: 'main',
  agent: 'claude',
  agent_detail: agent,
  configured_agent: 'claude',
  labels: ['amaru'],
  analyze_label: null,
  assignee: null,
  checks: ['check'],
  self_review: 'same_agent',
  reviewers: ['octocat'],
  waiting_for_sign_in: [],
  jira_token_set: false,
  settings: {
    repo: REPO,
    base_branch: 'main',
    fork: null,
    branch_prefix: 'amaru/',
    jira: null,
    tickets_from: null,
    intake: {
      labels: ['amaru'],
      assignee: null,
      skip_labels: [],
      priority_labels: [],
      analyze_label: null,
    },
    agent: 'claude',
    step_timeout: '45m',
    idle_timeout: '10m',
    checks: [{ name: 'check', run: 'make check', timeout: '30m', remote: false }],
    max_fix_rounds: 3,
    review: {
      self: 'same_agent',
      reviewer_agent: null,
      respond: true,
      reviewers: ['octocat'],
      max_rounds: 5,
      fix_ci: true,
      reaction: 'eyes',
    },
    workspace: { keep_blocked: '7d' },
  },
  source: 'file',
}

const TERMINAL: TicketState[] = ['DONE', 'CANCELLED']
const QUIET: TicketState[] = ['QUEUED', 'WAITING', 'AWAITING_REVIEW', 'BLOCKED', ...TERMINAL]

const info: Info = {
  version: '0.0.0-screenshots',
  poll_interval_seconds: 60,
  max_parallel: 2,
  bot_login: 'amaru-bot',
  projects: [project],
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
    projects: [REPO],
    runtimes: ['claude'],
    policy: [],
    overridden: [],
    problems: [],
  },
  setup_needed: false,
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
    key: null,
    title,
    body: '',
    origin: 'autonomous',
    goal: 'implement',
    state,
    reason: null,
    branch: `amaru/${number}`,
    base: 'main',
    stacked_on: null,
    worktree: null,
    session_id: null,
    session_agent: 'claude',
    pr_number: null,
    adopt_mode: null,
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
    ...extra,
  }
}

const tickets: Ticket[] = [
  ticket(1, 'IMPLEMENTING', 'Add a dark mode toggle to the settings page', 2, {
    body: 'The settings page should let people choose light, dark or the system theme.',
  }),
  ticket(2, 'AWAITING_REVIEW', 'Retry failed webhook deliveries', 40, {
    pr_number: 210,
    pr_url: `https://github.com/${REPO}/pull/210`,
    complete: true,
    self_reviewed: true,
  }),
  ticket(3, 'BLOCKED', 'Migrate the build to the new toolchain', 90, {
    reason: 'The checks fail on a test that also fails on main.',
    blocked_from: 'CHECKING',
    blocked_at: at(90),
  }),
  ticket(4, 'QUEUED', 'Document the export command', 120),
  ticket(5, 'DONE', 'Fix the pagination of the search results', 600, {
    pr_number: 198,
    pr_url: `https://github.com/${REPO}/pull/198`,
    complete: true,
  }),
]

const counts: TicketCounts = {
  by_state: { IMPLEMENTING: 1, AWAITING_REVIEW: 1, BLOCKED: 1, QUEUED: 1, DONE: 1 },
  total: tickets.length,
  by_agent: { claude: 4 },
}

const page: TicketPage = { tickets, total: tickets.length, page: 1, per_page: 50 }

const eventList: TicketEvent[] = [
  { id: 1, at: at(32), kind: 'CLAIMED', payload: { origin: 'autonomous' } },
  { id: 2, at: at(31), kind: 'AGENT_CHOSEN', payload: { agent: 'claude' } },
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

const events: TicketEvents = { events: eventList, has_more: false }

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

const runs: RunList = { runs: [], total: 0 }

const worktrees: Worktrees = {
  worktrees: [
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-101',
      bytes: 184_000_000,
      ticket: 1,
      reference: `${REPO}#101`,
      state: 'IMPLEMENTING',
      usage: 'active',
    },
  ],
  total_bytes: 184_000_000,
  disk: { size_bytes: 500_000_000_000, free_bytes: 320_000_000_000 },
}

// Resolve responses for the claim dialog, keyed by the `ref` query param.
const resolveResponses: Record<string, ResolvedRef> = {
  [`${REPO}#200`]: {
    kind: 'issue',
    title: 'Improve error handling in the API layer',
    author: 'octocat',
    open: true,
  },
  [`${REPO}#210`]: {
    kind: 'pull_request',
    title: 'Retry failed webhook deliveries',
    author: 'octocat',
    open: true,
    external: false,
  },
  [`${REPO}#201`]: {
    kind: 'issue',
    title: 'Add rate limiting to the webhook endpoint',
    author: 'octocat',
    open: true,
    existing_prs: [250],
    can_adopt: true,
  },
  [`${REPO}#260`]: {
    kind: 'pull_request',
    title: 'Fix flaky test in CI',
    author: 'contributor',
    open: true,
    external: true,
    maintainer_can_modify: false,
  },
}

/** A fixed answer, or one computed from the request URL. */
export type Answer = unknown | ((url: URL) => unknown)

/** The daemon's answers to GET requests, by path. */
export const ANSWERS: Record<string, Answer> = {
  '/api/info': info,
  '/api/tickets': page,
  '/api/tickets/counts': counts,
  '/api/projects/events': activity,
  '/api/runs': runs,
  '/api/worktrees': worktrees,
  '/api/resolve': (url: URL) => {
    const ref = url.searchParams.get('ref') ?? ''
    return resolveResponses[ref] ?? { kind: 'issue', title: ref, author: '', open: true }
  },
  '/api/interventions': [],
  '/api/workflows': [],
  '/api/projects/workflows': [],
  // Each ticket; its events only on the first fetch (limit without after),
  // polling fetches return an empty page.
  ...Object.fromEntries(
    tickets.flatMap((t) => [
      [`/api/tickets/${t.id}`, t],
      [`/api/tickets/${t.id}/pending`, pending],
      [
        `/api/tickets/${t.id}/events`,
        (url: URL) => {
          const noAfter = !url.searchParams.has('after')
          return noAfter ? events : { events: [], has_more: false }
        },
      ],
      [`/api/costs/tickets/${t.id}`, costs],
    ]),
  ),
}
