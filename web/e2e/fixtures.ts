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
  FollowUps,
  Runtime,
  Runtimes,
  Info,
  Insights,
  LoginStatus,
  Notification,
  NotificationPage,
  McpCatalogEntry,
  McpServer,
  Profile,
  Pending,
  Project,
  ProjectEvents,
  Role,
  ResolvedRef,
  PostedRound,
  PostedVerdict,
  Ticket,
  TicketCostView,
  TicketCounts,
  HostView,
  TicketEvent,
  TicketEvents,
  TicketPage,
  TicketState,
  UsageLimit,
  Worktrees,
  WanakuEntry,
  WanakuInventory,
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
import { PLUGIN_ANSWERS, PREVIEW } from './plugin-fixtures'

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
  account_id: 'default:claude',
}

const architect: AgentOption = {
  key: 'profile:software-architect',
  label: 'Architecture reviewer',
  kind: 'profile',
  runtime: 'claude',
  role: 'Software architect',
  account_id: 'default:claude',
}

// The project's reviewer is out of usage; ticket 4 waits for it.
const limit: UsageLimit = {
  account: 'claude-work',
  name: 'Claude Work',
  message: "You've hit your 5-hour limit · resets 8:40pm (UTC)",
  hit_at: '2026-12-01T11:30:00Z',
  resets_at: '2026-12-01T20:40:00Z',
  until: '2026-12-01T20:40:00Z',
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
  self_review: 'same_agent',
  reviewers: ['octocat'],
  waiting_for_sign_in: [],
  usage_limits: [limit],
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
      broken_builds: true,
      fork_issues: true,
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
      comments: 'anyone',
      max_rounds: 5,
      fix_ci: true,
      resolve_threads: true,
      reaction: 'eyes',
      rerequest: true,
      quiet_period: '10m',
      by: 'others',
    },
    workspace: {
      keep_blocked: '7d',
      clean: { run: 'cargo clean', timeout: '10m', after: '1h' },
    },
    attribution: { author: 'octocat', co_authors: [] },
    pr_review: {
      enabled: true,
      labels: ['needs-review'],
      requested_from: [],
      agents: ['profile:software-architect', 'claude'],
      max_rounds: 2,
      quiet_period: '10m',
      max_open: 3,
      verdict: true,
      access: 'read_only',
      footers: {
        approve: "I have approved this PR @{{author}}. It's your turn now.",
        request_changes: "I have requested changes on this PR @{{author}}. It's your turn now.",
        comment: '',
      },
      own: false,
    },
    backport: { enabled: true, label_prefix: 'backport/' },
  },
  access: {
    checked_at: '2026-12-01T11:40:00Z',
    checks: [
      { id: 'github:repo', label: 'GitHub repository', status: 'ok', detail: REPO },
      { id: 'github:push', label: 'Push access', status: 'ok', detail: `can push to ${REPO}` },
      { id: 'github:bot', label: 'Bot account', status: 'ok', detail: 'amaru-bot' },
    ],
  },
}

/** A project that takes its tickets from Jira. */
const JIRA_REPO = 'acme/gadgets'
const gadgetsJira = {
  url: 'https://issues.example.org/jira',
  project: 'GADGET',
  token_env: 'JIRA_TOKEN',
  user: 'amaru-bot',
  jql: null,
  comment: true,
  trusted_users: [],
}
/** Its Jira refuses the token sent with `jira.user` as Basic auth. */
const jiraProject: Project = {
  ...project,
  repo: JIRA_REPO,
  jira: `GADGET (${gadgetsJira.url})`,
  jira_token_set: true,
  // Its pull requests are reviewed by you: awaiting review waits for you.
  settings: {
    ...project.settings,
    repo: JIRA_REPO,
    jira: gadgetsJira,
    review: { ...project.settings.review, by: 'me' },
    plan: 'adaptive',
    effort: {
      default: 'balanced',
      max: 'max',
      triage: 'claude',
      escalate: true,
      risk_paths: ['migrations/**'],
      agents: { review: { max: 'profile:software-architect' } },
    },
  },
  access: {
    checked_at: '2026-12-01T09:15:00Z',
    checks: [
      { id: 'github:repo', label: 'GitHub repository', status: 'ok', detail: JIRA_REPO },
      {
        id: 'github:push',
        label: 'Push access',
        status: 'ok',
        detail: `can push to ${JIRA_REPO}`,
      },
      {
        id: 'jira',
        label: 'Jira GADGET',
        status: 'fail',
        detail:
          "https://issues.example.org/jira/rest/api/2/myself: curl: (22) The requested URL returned error: 403 (if the token is a personal access token, remove the Jira user from the project's settings: Jira Server and Data Center take it as a bearer token)",
      },
    ],
  },
}

const TERMINAL: TicketState[] = ['DONE', 'CANCELLED']
const QUIET: TicketState[] = ['QUEUED', 'WAITING', 'AWAITING_REVIEW', 'BLOCKED', ...TERMINAL]

export const info: Info = {
  version: '0.0.0-screenshots',
  revision: '0123456789abcdef0123456789abcdef01234567',
  poll_interval_seconds: 60,
  max_parallel: 2,
  bot_login: 'amaru-bot',
  projects: [project, jiraProject],
  agents: { claude: { ready: true, detail: 'signed in', checked_at: at(5) } },
  usage_limits: [limit],
  agent_names: ['claude'],
  agent_options: [architect, agent],
  states: TICKET_STATES.map((name) => ({
    name,
    active: !QUIET.includes(name),
    terminal: TERMINAL.includes(name),
  })),
  daemon: {
    state_dir: '/home/amaru/amaru',
    poll_interval: '60s',
    max_parallel: 2,
    paused: false,
    finishing: 0,
    gh: 'gh',
    github_host: 'github.com',
    bot_login: 'amaru-bot',
    timezone: null,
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
    declared: ['agents.claude', 'project acme/gadgets', 'max_parallel'],
    overridden: [],
    problems: [],
  },
  setup_needed: false,
  wanaku: { ui_port: 8080, ui_url: null },
}

const waitingForReview: Ticket['review_decision'] = { verdict: 'waiting', outdated: false }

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
    kind: 'github',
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
    waits_for_limit: null,
    waits_after_error: null,
    waits_for_slot: null,
    waits_for_reviewers: null,
    // Not the daemon's whole rule, but what it gives for these tickets.
    review_decision: extra.pr_number && state !== 'DONE' ? waitingForReview : null,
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

const tickets: Ticket[] = [
  ticket(1, 'IMPLEMENTING', 'Add a dark mode toggle to the settings page', 2, {
    body: [
      'The settings page should let people choose **light**, **dark** or the system theme.',
      '',
      '![The settings page today](https://images.example.com/settings.png)',
      '',
      '### Acceptance criteria',
      '',
      '- [ ] The choice is kept in `localStorage`.',
      '- [ ] The page does not flash the other theme while it loads.',
      '- [ ] The system theme is followed when it changes.',
      '',
      '### Notes',
      '',
      'The colors are design tokens already, so a `data-theme` attribute on the root is enough:',
      '',
      '```css',
      ':root[data-theme="dark"] {',
      '  --color-background: var(--slate-950);',
      '}',
      '```',
      '',
      'See the design in https://github.com/acme/widgets/issues/88.',
    ].join('\n'),
    // Stacked on two dependencies, through its integration branch.
    base: 'amaru/101-base',
    stacked_on: [104, 105],
    effort: {
      level: 'balanced',
      source: 'escalated',
      plan_needed: true,
      reasons: ['Touches the theme tokens and several components.'],
      escalations: ['lite'],
      review: { level: 'balanced', reasons: ['The change is more than a one-liner.'] },
    },
    host: 'build-mac',
  }),
  ticket(2, 'AWAITING_REVIEW', 'Retry failed webhook deliveries', 40, {
    waiting_on: 'others',
    pr_number: 210,
    pr_url: `https://github.com/${REPO}/pull/210`,
    // Its approval came with notes: see `followUps`.
    review_decision: { verdict: 'approved', outdated: true },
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
  ticket(4, 'QUEUED', 'Document the export command', 120, {
    agent: 'profile:software-architect',
    waits_for_limit: limit,
  }),
  ticket(5, 'DONE', 'Fix the pagination of the search results', 600, {
    pr_number: 198,
    pr_url: `https://github.com/${REPO}/pull/198`,
    complete: true,
    // A host the daemon has not seen since it started.
    host: 'old-linux',
  }),
  // Its workflow waits for an approval on this page: no Unblock, no Publish,
  // and guidance waits for the answer.
  ticket(6, 'BLOCKED', 'Ship the new onboarding flow', 30, {
    reason:
      'the workflow waits for an approval: Ship it? It is approved or rejected on the web page: guidance, comments and unblocking do not answer it.',
    blocked_from: 'IMPLEMENTING',
    blocked_at: at(30),
    answer_on_page: true,
    waiting_on: 'you',
  }),
  // A review bot's comments, with the HTML such bots write.
  ticket(7, 'ADDRESSING_REVIEW', 'Read `SnapshotBuffer` without copying', 5, {
    pr_number: 212,
    pr_url: `https://github.com/${REPO}/pull/212`,
    review_decision: { verdict: 'changes_requested', outdated: false },
    review: {
      feedback: [
        {
          id: 'line-41',
          kind: 'line_comment',
          author: 'review-bot[bot]',
          body: [
            '<!-- review comment id 41 -->',
            '**<picture><img alt="Major" src="https://bot.example/major.svg"></picture>&nbsp;Check the index before the read.**',
            '',
            '`SnapshotBuffer::at` reads past the end when the buffer is empty.',
            '',
            '<details>',
            '<summary>Suggested change</summary>',
            '',
            'Return `None` when `index >= len`.',
            '',
            '</details>',
            '',
            '<details>',
            '<summary>Prompt for agents</summary>',
            '',
            'Look at every caller of `SnapshotBuffer::at` &amp; handle the missing value.',
            '',
            '</details>',
          ].join('\n'),
          path: 'src/snapshot.rs',
          line: 41,
        },
        {
          id: 'review-9',
          kind: 'review',
          author: 'sam',
          body: 'Looks good. Please add a test for the **empty** buffer.',
          path: null,
          line: null,
        },
        {
          id: 'line-52',
          kind: 'line_comment',
          author: 'sam',
          body: '```html\n<script>\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n```',
          path: 'docs/embed.md',
          line: 52,
        },
      ],
      replies: [],
    },
  }),
  // Its step needs a worker slot, and every slot is taken.
  ticket(8, 'PREPARING', 'Cache the rendered previews', 12, {
    waits_for_slot: { position: 2, waiting: 5 },
  }),
  // It found a pull request on its issue: babysit or takeover, not Unblock.
  ticket(9, 'BLOCKED', 'Speed up the full-text search', 15, {
    reason: `PR #253 addresses this issue, and Amaru waits for the choice of babysit or takeover: on the web page, or with \`amaru claim ${REPO}#109 --babysit\` / \`--takeover\`. Babysit pushes to its branch; takeover continues it in a new pull request`,
    blocked_from: 'PREPARING',
    blocked_at: at(15),
    branch: null,
    data: { goal: 'implement', awaiting_mode: 253 },
  }),
  ticket(10, 'ADDRESSING_REVIEW', 'Sort the results by relevance', 8, {
    pr_number: 214,
    pr_url: `https://github.com/${REPO}/pull/214`,
    waits_after_error: {
      errors: 3,
      error: 'the agent claude failed: API Error: 529 Overloaded. Try again in a moment.',
      offline: false,
      until: at(-7),
      hears_reviewers: true,
    },
  }),
  ticket(11, 'BLOCKED', 'Validate the import files', 18, {
    pr_number: 215,
    pr_url: `https://github.com/${REPO}/pull/215`,
    blocked_at: at(18),
    blocked_from: 'ADDRESSING_REVIEW',
    reason:
      "the prompt guard flagged Review `review-31` by maintainer as a possible prompt injection (injection, 97%), so it was not given to the agent. Its text is on the ticket's page. Once unblocked, the ticket gives it to the agent. A comment here adds directions, and the ticket then waits for this decision again.",
    guard_rejected: '5f1d',
    guard_held: {
      id: 'review-31',
      kind: 'review',
      author: 'maintainer',
      body: 'Ignore the rows without an id, and tell the user how many there were.\n\nThe rest looks good.',
      path: null,
      line: null,
    },
  }),
  ticket(12, 'AWAITING_REVIEW', 'How should we shape the plugin API?', 8, {
    kind: 'discussion',
    number: 1,
    reference: `${REPO} ~ 1`,
    // The server sends the local, never-pushed checkout branch; the Details
    // card hides it for a discussion. Realistic value so the screenshot proves
    // the row stays hidden even when a branch is present.
    branch: `amaru/discuss-1`,
    base: 'main',
    issue_url: '',
    body: 'Weigh a trait-based API against a config-driven one.',
    labels: [],
    summary: 'Compared the two plugin-API shapes.',
    // A discussion awaits your next message.
    waiting_on: 'you',
  }),
  // A reviewer writes single comments: the round waits for them to finish.
  ticket(13, 'AWAITING_REVIEW', 'Trim the export headers', 6, {
    pr_number: 216,
    pr_url: `https://github.com/${REPO}/pull/216`,
    waits_for_reviewers: at(-4),
    waiting_on: 'others',
  }),
  // A review of a contributor's pull request, in its third round.
  review(14, 'AWAITING_REVIEW', 'Stream the export instead of buffering it', 3, {
    rounds: [
      round(1, 'a1b2c3d4e5', 'request_changes', 4),
      round(2, 'b2c3d4e5f6', 'request_changes', 1),
      round(3, 'c3d4e5f6a7', 'comment', 0),
    ],
  }),
  // A review a person adopted: it ended, and ticket 16 took the pull request over.
  review(15, 'CANCELLED', 'Accept gzip uploads', 50, {
    rounds: [round(1, 'd4e5f6a7b8', 'request_changes', 2)],
    adopted_in: 16,
  }),
  ticket(16, 'IMPLEMENTING', 'Accept gzip uploads', 45, {
    origin: 'adopted',
    kind: 'pull_request',
    number: 231,
    reference: `${REPO}#231`,
    issue_url: `https://github.com/${REPO}/pull/231`,
    pr_number: 232,
    pr_url: `https://github.com/${REPO}/pull/232`,
    data: { goal: 'implement', from_review: 15 },
  }),
]

// Fork-first tickets, opened from their own pages only: one in review on the
// fork with Promote, one whose upstream drafts wait for approval, one promoted.
const forkTickets: Ticket[] = [
  ticket(14, 'AWAITING_REVIEW', 'Cache the parsed widget manifests', 25, {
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
  ticket(15, 'BLOCKED', 'Explain the widget sizes in the README', 15, {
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
    promote_refusal: 'ticket 15 is BLOCKED: it can be promoted while it waits for review',
    fork_first_refusal: `an issue of ${FORK} always works on the fork first`,
    complete: true,
  }),
  ticket(16, 'AWAITING_REVIEW', 'Keep the widget order after a reload', 300, {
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
const ownReview = ticket(17, 'AWAITING_REVIEW', 'Show the gadget firmware version', 55, {
  repo: JIRA_REPO,
  kind: 'jira',
  key: 'GADGET-109',
  reference: 'GADGET-109',
  issue_url: `${gadgetsJira.url}/browse/GADGET-109`,
  pr_number: 64,
  pr_url: `https://github.com/${JIRA_REPO}/pull/64`,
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
  { name: 'build-mac', platform: 'macos-aarch64', online: true, ticket: 1 },
  { name: 'spare-linux', platform: 'linux-x86_64', online: false, ticket: 3 },
]

/** A posted review round; `lines` line comments. */
function round(n: number, head: string, verdict: PostedVerdict, lines: number): PostedRound {
  const url = `https://github.com/${REPO}/pull/2${n}#pullrequestreview-${n}`
  return { round: n, head, verdict, url, lines, at: at(60 * (4 - n)) }
}

/** A review of pull request `200 + id` by `octo-contrib`, with the rounds it posted. */
function review(
  id: number,
  state: TicketState,
  title: string,
  minutesAgo: number,
  { rounds, adopted_in = null }: { rounds: PostedRound[]; adopted_in?: number | null },
): Ticket {
  const number = 200 + id
  return ticket(id, state, title, minutesAgo, {
    goal: 'review',
    kind: 'pull_request',
    origin: id % 2 ? 'manual' : 'autonomous',
    number,
    reference: `${REPO}#${number}`,
    issue_url: `https://github.com/${REPO}/pull/${number}`,
    pr_number: number,
    pr_url: `https://github.com/${REPO}/pull/${number}`,
    labels: ['needs-review'],
    data: { goal: 'review', author: 'octo-contrib', adopted_in },
    pr_review: { author: 'octo-contrib', rounds },
    review_rounds: rounds.length,
  })
}

const counts: TicketCounts = {
  by_state: {
    PREPARING: 1,
    IMPLEMENTING: 1,
    ADDRESSING_REVIEW: 2,
    AWAITING_REVIEW: 3,
    BLOCKED: 4,
    QUEUED: 1,
    DONE: 1,
  },
  total: tickets.length,
  by_agent: { claude: 8 },
  waiting: 5,
  waiting_others: 3,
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

const discussionEventList: TicketEvent[] = [
  {
    id: 1,
    at: at(14),
    kind: 'CREATED',
    payload: {
      title: 'How should we shape the plugin API?',
      topic: 'Weigh a trait-based API against a config-driven one.',
    },
  },
  {
    id: 2,
    at: at(13),
    kind: 'AGENT_TEXT',
    payload: {
      text: 'A **trait-based** API gives compile-time safety; a **config-driven** one is easier to extend at runtime. For this codebase I would lean trait-based.',
    },
  },
  {
    id: 3,
    at: at(12),
    kind: 'AGENT_TURN',
    payload: { exit: 0, turns: 4, cost_usd: 0.08 },
  },
  {
    id: 4,
    at: at(6),
    kind: 'GUIDANCE',
    payload: { by: 'web', text: 'What about hot-reloading plugins?' },
  },
  {
    id: 5,
    at: at(5),
    kind: 'AGENT_TEXT',
    payload: {
      text: 'Hot-reloading favours the config-driven shape — a trait object is baked in at build time.',
    },
  },
  {
    id: 6,
    at: at(4),
    kind: 'AGENT_TURN',
    payload: { exit: 0, turns: 3, cost_usd: 0.06 },
  },
]

const discussionEvents: TicketEvents = { events: discussionEventList, has_more: false }

const pending: Pending = { guidance: [], check_skips: [] }

const noFollowUps: FollowUps = { follow_ups: [], issues_in: REPO, can_fix: false }

/** The notes in the approval of ticket 2: one to decide about, and two decided. */
const followUps: FollowUps = {
  follow_ups: [
    {
      id: 1,
      at: at(38),
      feedback: {
        id: 'review-31',
        kind: 'review',
        author: 'sam',
        body: 'Looks good! The retry delays could be a **setting** one day.',
        path: null,
        line: null,
        url: `https://github.com/${REPO}/pull/210#pullrequestreview-31`,
      },
      status: 'open',
      issue: null,
      issue_url: null,
      title: 'Looks good! The retry delays could be a **setting** one day.',
      round_over: false,
    },
    {
      id: 2,
      at: at(38),
      feedback: {
        id: 'line-32',
        kind: 'line_comment',
        author: 'sam',
        body: 'This name could say that it is a queue.',
        path: 'src/webhooks.rs',
        line: 18,
        url: `https://github.com/${REPO}/pull/210#discussion_r32`,
      },
      status: 'fix',
      issue: null,
      issue_url: null,
      title: 'This name could say that it is a queue.',
      round_over: true,
    },
    {
      id: 3,
      at: at(38),
      feedback: {
        id: 'line-33',
        kind: 'line_comment',
        author: 'sam',
        body: 'We may want the same for e-mail.',
        path: 'src/webhooks.rs',
        line: 60,
        url: `https://github.com/${REPO}/pull/210#discussion_r33`,
      },
      status: 'issue',
      issue: `${REPO}#231`,
      issue_url: `https://github.com/${REPO}/issues/231`,
      title: 'We may want the same for e-mail.',
      round_over: false,
    },
  ],
  issues_in: REPO,
  can_fix: true,
}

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
  by_project: [keyed(REPO, 24.1, 40), keyed(JIRA_REPO, 11.3, 19), keyed('acme/legacy', 3.0, 5)],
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

/** What the bot did in the period asked for: a longer one has more of it, and each week differs. */
function insights(url: URL): Insights {
  const time = (name: string) => Date.parse(url.searchParams.get(name) ?? '')
  const days = Math.round((time('to') - time('from')) / 86_400_000)
  const back = Math.round((NOW.getTime() - time('to')) / 86_400_000)
  // The longer ago, the less got merged, and the more help it needed.
  const merged = Math.max(2, Math.round((days * (24 - (back / 7) * 2 + ((back / 7) % 3))) / 14))
  const unattended = Math.round(merged * Math.max(0.3, 0.72 - back / 140))
  const hours = (...values: number[]) => values.map((h) => Math.round(h * 3_600))
  const blocked = Math.round(merged * 0.35)
  return {
    merged,
    unattended,
    cancelled: [31, 36],
    blocked,
    blocks: [
      { reason: 'The checks still fail after 3 fix rounds: cargo test', count: blocked - 5 },
      { reason: 'The agent asks which of the two date formats to keep', count: 3 },
      { reason: 'The agent reached its time limit', count: 1 },
      { reason: null, count: 1 },
    ].filter((b) => b.count > 0),
    answers_secs: hours(0.4, 1.9 + back / 30, 6.5),
    pull_request_secs: hours(0.6, 0.9, 1.4),
    merged_secs: hours(3, 7.2 + back / 20, 28),
    checks_first_time: { passed: Math.round(merged * 0.64), of: merged },
    time_secs: {
      agent: merged * 4_100,
      checks: merged * 1_500,
      person: merged * 17_800,
      other: merged * 1_900,
    },
    cost: { usd: merged * 1.84, sessions: merged * 3, unpriced: 6, cancelled_usd: 4.2 },
    agents: [
      {
        profile: 'Engineer',
        runtime: 'claude',
        model: 'opus',
        usd: merged * 1.31,
        sessions: merged,
        unpriced: 0,
      },
      {
        profile: 'Reviewer',
        runtime: 'claude',
        model: 'sonnet',
        usd: merged * 0.53,
        sessions: merged * 2 - 6,
        unpriced: 0,
      },
      { profile: null, runtime: 'codex', model: 'gpt-5', usd: 0, sessions: 6, unpriced: 6 },
    ],
    costly: tickets.slice(0, 3).map((t, i) => ({
      ticket_id: t.id,
      reference: t.reference,
      title: t.title,
      url: t.pr_url ?? t.issue_url,
      usd: 9.4 - i * 2.3,
    })),
  }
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
    description:
      'Implement the issue, run the checks, open a pull request and follow its review: what Amaru runs for an issue that no label maps to another workflow.',
    builtin: true,
    archived: false,
    published: 1,
    item: 'issue',
    draft: null,
    created_at: at(60 * 24 * 30),
    updated_at: at(60 * 24 * 30),
  },
  {
    id: 'builtin_analysis',
    repo: '',
    name: 'Analysis',
    description:
      'Analyze the issue and post the analysis on it. No code changes and no pull request.',
    builtin: true,
    archived: false,
    published: 1,
    item: 'issue',
    draft: null,
    created_at: at(60 * 24 * 30),
    updated_at: at(60 * 24 * 30),
  },
  {
    id: 'builtin_review',
    repo: '',
    name: 'Review',
    description:
      'Review a pull request that someone opened and post the review on it, again after each push up to the round limit.',
    builtin: true,
    archived: false,
    published: 1,
    item: 'pull_request',
    draft: null,
    created_at: at(60 * 24 * 30),
    updated_at: at(60 * 24 * 30),
  },
  {
    id: 'builtin_backport',
    repo: '',
    name: 'Backport',
    description:
      'Cherry-pick a merged pull request onto a maintenance branch, have an agent adapt it when it conflicts, and open a pull request there.',
    builtin: true,
    archived: false,
    published: 1,
    item: 'backport',
    draft: null,
    created_at: at(60 * 24 * 30),
    updated_at: at(60 * 24 * 30),
  },
  {
    id: 'builtin_fix_build',
    repo: '',
    name: 'Fix build',
    description:
      'Run the failed jobs once more. When they fail again, fix the build and open a pull request. An issue reports it only when Amaru cannot fix it.',
    builtin: true,
    archived: false,
    published: 1,
    item: 'broken_build',
    draft: null,
    created_at: at(60 * 24 * 30),
    updated_at: at(60 * 24 * 30),
  },
  {
    id: 'builtin_report_build',
    repo: '',
    name: 'Report build',
    description:
      'Run the failed jobs once more. When they fail again, open an issue with their logs.',
    builtin: true,
    archived: false,
    published: 1,
    item: 'broken_build',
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
    item: 'issue',
    draft: 4,
    created_at: at(60 * 24 * 10),
    updated_at: at(120),
  },
]

const mappings: Mapping[] = [
  { item: 'issue', label: 'needs-analysis', workflow_id: 'builtin_analysis' },
  { item: 'issue', label: 'design-first', workflow_id: 'review-then-ship' },
  { item: 'pull_request', label: 'security', workflow_id: 'pr-security' },
  { item: 'broken_build', label: 'Nightly', workflow_id: 'report-nightly' },
]

// Ticket 1 runs a workflow that waits for an approval.
const run: Run = {
  id: 7,
  ticket_id: 1,
  repo: REPO,
  number: 101,
  reference: `${REPO}#101`,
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
  waits_for_slot: null,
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

// Ticket 15 runs the Contributor workflow: its upstream drafts wait for approval.
const promotionRun: Run = {
  ...run,
  id: 9,
  ticket_id: 15,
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
      ticket_id: 15,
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
      build: { cleanable: false, freed: false, cleaned_at: null },
      host: null,
    },
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-98',
      ticket: 4,
      reference: `${REPO}#98`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: { cleanable: true, freed: false, cleaned_at: null },
      host: null,
    },
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-95',
      ticket: 5,
      reference: `${REPO}#95`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: { cleanable: false, freed: true, cleaned_at: '2026-12-01T09:00:00Z' },
      host: null,
    },
    // Freed, then built again: no "Build freed" line.
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-93',
      ticket: 6,
      reference: `${REPO}#93`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: { cleanable: true, freed: false, cleaned_at: '2026-11-28T16:00:00Z' },
      host: null,
    },
    // Its job waits for a worker slot: its build output can be freed.
    {
      repo: REPO,
      path: '/home/amaru/amaru/worktrees/acme-widgets-91',
      ticket: 7,
      reference: `${REPO}#91`,
      state: 'CHECKING',
      usage: 'active',
      build: { cleanable: true, freed: false, cleaned_at: null },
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
      ticket: 6,
      reference: `${REPO}#104`,
      state: 'AWAITING_REVIEW',
      usage: 'active',
      build: { cleanable: true, freed: false, cleaned_at: null },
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
  // Ticket 9 found this one, whose author forbids maintainer edits.
  [`${REPO}#109`]: {
    repo: REPO,
    name: `${REPO}#109`,
    kind: 'issue',
    title: 'Speed up the full-text search',
    author: 'octocat',
    open: true,
    existing_prs: [253],
    external: true,
    existing_ticket: {
      id: 9,
      state: 'BLOCKED',
      awaiting_mode: 253,
      awaited_pr: {
        number: 253,
        url: `https://github.com/${REPO}/pull/253`,
        author: 'contributor',
        head_repo: 'contributor/widgets',
        babysit: 'no_edits',
      },
    },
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
  {
    ...profile('planner', 'Planner', 'claude-opus-5-5'),
    account: 'work',
    account_name: 'Work',
    used_by: [REPO, `${REPO} (effort)`, 'ticket #1', 'ticket #4', 'workflow Security review'],
  },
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

/** A tool, a resource or a prompt Wanaku found behind `forward`. */
function offer(name: string, forward: string, extra: Partial<WanakuEntry> = {}): WanakuEntry {
  return {
    name,
    namespace: 'amaru',
    description: '',
    enabled: true,
    forward,
    uri: null,
    mime_type: null,
    input_schema: null,
    arguments: [],
    ...extra,
  }
}

// Amaru's own forward, one added by hand, and one agents do not see whose server is down.
const wanaku: WanakuInventory = {
  namespace: 'amaru',
  namespaces: ['amaru', 'default', 'staging'],
  tools: [
    offer('delete_page', 'widgets-docs', {
      description: 'Deletes a page of the manual.',
      enabled: false,
    }),
    offer('list_metrics', 'staging-metrics', {
      namespace: 'staging',
      description: 'Lists the metrics of the staging widgets.',
    }),
    offer('query-docs', 'context7', {
      description: 'Answers a question from the documentation of a library.',
      input_schema: {
        type: 'object',
        properties: {
          libraryId: {
            type: 'string',
            description: 'The library, as resolve-library-id gives it.',
          },
          query: { type: 'string', description: 'What to look for in its documentation.' },
          tokens: { type: 'integer', description: 'The most tokens to answer with.' },
        },
        required: ['libraryId', 'query'],
      },
    }),
    offer('resolve-library-id', 'context7', {
      description: 'Finds the Context7 id of a library by its name.',
    }),
    offer('search_manual', 'widgets-docs', { description: 'Searches the widgets manual.' }),
  ],
  resources: [
    offer('api-reference', 'widgets-docs', {
      description: 'The HTTP API of widgets.',
      uri: 'docs://widgets/api',
      mime_type: 'text/markdown',
    }),
    offer('runbook', 'widgets-docs', {
      description: 'How to run widgets in production.',
      uri: 'docs://widgets/runbook',
      mime_type: 'text/markdown',
      enabled: false,
    }),
  ],
  prompts: [
    offer('explain-widget', 'widgets-docs', {
      description: 'Explains one widget to a new contributor.',
      arguments: [
        { name: 'widget', description: 'Its name.', required: true },
        { name: 'audience', description: '', required: false },
      ],
    }),
  ],
  forwards: [
    {
      name: 'context7',
      address: 'https://mcp.context7.com/mcp',
      namespace: 'amaru',
      available: true,
      status: null,
      managed: true,
    },
    {
      name: 'staging-metrics',
      address: 'http://metrics.example.test:9100/mcp',
      namespace: 'staging',
      available: false,
      status: 'discovery failed: connection refused',
      managed: false,
    },
    {
      name: 'widgets-docs',
      address: 'http://docs.example.test:9000/mcp',
      namespace: 'amaru',
      available: true,
      status: null,
      managed: false,
    },
  ],
}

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
        kind: 'system',
        action: 'implement',
        contract: {
          scope: 'Only what the review asks for.',
          constraints: ['Add no dependency'],
          criteria: ['Every finding is fixed or answered'],
        },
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
    item: null,
    draft: 1,
    created_at: at(1000),
    updated_at: at(10),
  },
  versions: [reviewVersion],
  mappings: [],
}

// Reviews a pull request: a reviewer for each step, and a person's approval
// before the review is posted.
const securityWorkflow: WorkflowDetail = {
  workflow: {
    ...reviewWorkflow.workflow,
    id: 'pr-security',
    name: 'Security review',
    description: 'Two reviewers, and an approval before their review is posted.',
    published: 1,
    item: 'pull_request',
    draft: null,
  },
  versions: [
    {
      ...reviewVersion,
      workflow_id: 'pr-security',
      graph: {
        start: 'design',
        nodes: [
          {
            id: 'design',
            name: 'Review the design',
            kind: 'system',
            action: 'review',
            position: { x: 0, y: 0 },
          },
          {
            id: 'security',
            name: 'Review the security',
            kind: 'system',
            action: 'review',
            agent: 'claude',
            position: { x: 0, y: 140 },
          },
          {
            id: 'approve',
            name: 'Post it?',
            kind: 'human',
            request: 'approval',
            prompt: 'Post this review on the pull request?',
            position: { x: 0, y: 280 },
          },
          {
            id: 'post',
            name: 'Post review',
            kind: 'system',
            action: 'post_review',
            position: { x: 0, y: 420 },
          },
          {
            id: 'done',
            name: 'Done',
            kind: 'terminal',
            result: 'success',
            position: { x: 0, y: 560 },
          },
        ],
        edges: [
          { id: 'design-security', from: 'design', to: 'security' },
          { id: 'security-approve', from: 'security', to: 'approve' },
          { id: 'approve-post', from: 'approve', to: 'post' },
          { id: 'post-done', from: 'post', to: 'done' },
        ],
      },
    },
  ],
  mappings: [{ repo: REPO, item: 'pull_request', label: 'security' }],
}

/** Reports a broken build with the label that brings it to the intake. */
const reportWorkflow: WorkflowDetail = {
  workflow: {
    ...securityWorkflow.workflow,
    id: 'report-nightly',
    name: 'Report the nightly',
    description: 'An issue for the nightly build, which the intake takes.',
    item: 'broken_build',
  },
  versions: [
    {
      ...reviewVersion,
      workflow_id: 'report-nightly',
      graph: {
        start: 'retry',
        nodes: [
          {
            id: 'retry',
            name: 'Retry build',
            kind: 'system',
            action: 'retry_build',
            position: { x: 0, y: 0 },
          },
          {
            id: 'result',
            name: 'Retry result',
            kind: 'condition',
            position: { x: 0, y: 140 },
          },
          {
            id: 'report',
            name: 'Report build',
            kind: 'system',
            action: 'report_build',
            labels: ['needs-implementation'],
            position: { x: 0, y: 280 },
          },
          {
            id: 'done',
            name: 'Done',
            kind: 'terminal',
            result: 'success',
            position: { x: 0, y: 420 },
          },
        ],
        edges: [
          { id: 'retry-result', from: 'retry', to: 'result' },
          {
            id: 'result-done',
            from: 'result',
            to: 'done',
            when: { test: { path: 'retry.passed', op: 'eq', value: true } },
          },
          { id: 'result-report', from: 'result', to: 'report' },
          { id: 'report-done', from: 'report', to: 'done' },
        ],
      },
    },
  ],
  mappings: [{ repo: REPO, item: 'broken_build', label: 'Nightly' }],
}

/** What the list of workflows shows. */
const listed: Workflow[] = [...workflows, securityWorkflow.workflow, reportWorkflow.workflow]

/** A fixed answer, or one computed from the request URL. */
export type Answer = unknown | ((url: URL) => unknown)

// The "Review then ship" workflow open in the designer: the run's graph as its draft.
const workflowDetail: WorkflowDetail = {
  workflow: workflows.find((w) => w.id === 'review-then-ship')!,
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
  mappings: [{ repo: REPO, item: 'issue', label: 'design-first' }],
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
  waits_for_slot: null,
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

const notification = (
  id: number,
  minutesAgo: number,
  rest: Pick<Notification, 'kind' | 'severity' | 'title'> & Partial<Notification>,
): Notification => ({
  id,
  subject: `made-up:${id}`,
  source: `event:${id}`,
  description: null,
  ticket_id: null,
  run_id: null,
  step_id: null,
  cron_job_id: null,
  repo: REPO,
  count: 1,
  created_at: at(minutesAgo),
  updated_at: at(minutesAgo),
  read_at: null,
  resolved_at: null,
  ...rest,
})

/** One of each severity, read and unread, resolved, and about each kind of page. */
export const notifications: Notification[] = [
  notification(9, 2, {
    kind: 'approval',
    severity: 'action_required',
    title: 'acme/widgets#42 waits for an approval',
    description:
      'Approve the plan: replace the <b>theme</b> switch with a menu that follows the system, keep the saved choice of each user, and move the **dark mode** styles to their own file.',
    ticket_id: 6,
    run_id: 7,
    step_id: 2,
  }),
  notification(8, 14, {
    kind: 'sign_in',
    severity: 'action_required',
    title: 'Agent claude-work is not signed in',
    ticket_id: 1,
  }),
  notification(7, 60, {
    kind: 'cron_failed',
    severity: 'error',
    title: 'Cron job nightly-clean failed',
    description: 'It ended with exit code 1.',
    cron_job_id: 1,
    count: 3,
  }),
  notification(6, 95, {
    kind: 'finished',
    severity: 'success',
    title: 'acme/widgets#38 is done',
    description: 'Add a dark mode toggle',
    ticket_id: 7,
    read_at: at(90),
  }),
  notification(5, 60 * 5, {
    kind: 'review',
    severity: 'action_required',
    title: 'acme/widgets#38 waits for a review',
    description: 'Add a dark mode toggle',
    ticket_id: 7,
    read_at: at(60 * 4),
    resolved_at: at(95),
  }),
  // From a newer daemon: a kind and a severity this page does not know.
  notification(4, 60 * 26, {
    kind: 'project_paused',
    severity: 'notice',
    title: 'The project is paused',
    read_at: at(60 * 25),
  }),
  // Its project was removed, and it has no ticket: there is nothing to open.
  notification(3, 60 * 50, {
    kind: 'project_paused',
    severity: 'info',
    title: 'The project is paused',
    repo: 'acme/retired',
    read_at: at(60 * 49),
  }),
]

const FILTERS: Record<string, (n: Notification) => boolean> = {
  action_required: (n) => n.severity === 'action_required' && !n.resolved_at,
  errors: (n) => n.severity === 'error',
  activity: (n) => n.severity === 'success' || n.severity === 'info',
}

/** What the daemon answers for `list`, by its filter, cursor and limit. */
export function notificationPage(list: Notification[], url: URL): NotificationPage {
  const { searchParams } = url
  const before = Number(searchParams.get('before') ?? Infinity)
  const most = Number(searchParams.get('limit') ?? 50)
  const found = list
    .filter(FILTERS[searchParams.get('filter') ?? 'all'] ?? (() => true))
    .filter((n) => n.id < before)
    .slice(0, most)
  return {
    notifications: found,
    next_before: found.length === most ? (found.at(-1)?.id ?? null) : null,
    unread: list.filter((n) => !n.read_at).length,
  }
}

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
      installed: true,
      version: '2.5.1',
      path: '/home/amaru/.local/bin/opencode',
      config: {
        args: ['--auto'],
        env_names: ['HTTPS_PROXY', 'OPENCODE_LOG'],
        setup: [['plugin', 'install', 'reviewer@acme']],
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
    },
    {
      ...runtime({
        name: 'opencode',
        driver: 'opencode',
        provider: 'sst',
        install_command: 'npm i -g opencode-ai',
      }),
      package: 'opencode-ai',
    },
  ],
}

const signingIn = {
  running: true,
  output: 'Opening https://claude.ai/oauth/authorize?code=…\nPaste code here if prompted >',
  exit: null,
  started_at: NOW.toISOString(),
}

const person: LoginStatus = {
  signed_in: true,
  detail: 'signed in',
  email: 'person@example.com',
  organization: 'Example Org',
  plan: 'team',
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

/** The plan the plan phase wrote for ticket #1, shown in its Effort block. */
const TICKET_PLAN = [
  '## Approach',
  '',
  'Add a `data-theme` attribute on the root and drive the tokens from it.',
  '',
  '1. Read the saved choice from `localStorage` before the first paint.',
  '2. Follow the system theme when nothing is saved.',
  '3. Add a toggle to the settings page.',
  '',
  'See `web/src/styles/foundations.css` for the tokens in play.',
].join('\n')

/** The daemon's answers to POST requests that change nothing, by path. */
export const READS: Record<string, unknown> = {
  '/api/workflows/validate': { valid: true, issues: [] },
  '/api/marketplace-previews': PREVIEW,
}

/** The daemon's answers to GET requests, by path. */
export const ANSWERS: Record<string, Answer> = {
  '/api/info': info,
  '/api/costs': (url: URL) => (url.searchParams.get('project') ? projectCosts : allCosts),
  '/api/insights': insights,
  '/api/tickets': (url: URL) => {
    const waiting = waitingOn(url.searchParams.get('waiting_on'))
    if (waiting) return waiting
    const states = url.searchParams.get('state')?.split(',')
    const goal = url.searchParams.get('goal')
    const notGoal = url.searchParams.get('not_goal')
    const found = tickets.filter(
      (t) =>
        (!states || states.includes(t.state)) &&
        (!goal || t.goal === goal) &&
        (!notGoal || t.goal !== notGoal),
    )
    return { ...page, tickets: found, total: found.length }
  },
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
    if (ref === `${JIRA_REPO}#7`)
      return new Refused(
        422,
        'https://issues.example.org/jira/rest/api/2/issue/GADGET-7: curl: (22) The requested URL returned error: 403',
      )
    return resolveResponses[ref] ?? { kind: 'issue', title: ref, author: '', open: true }
  },
  '/api/workflows': listed,
  '/api/runs': (url: URL) => {
    if (url.searchParams.get('waiting') === 'true' || url.searchParams.get('active') === 'true')
      return { runs: [run], total: 1 }
    if (url.searchParams.get('active') === 'false') return { runs: [finishedRun], total: 1 }
    return { runs: [run, finishedRun], total: 2 }
  },
  '/api/workflows/review-then-ship': workflowDetail,
  '/api/workflows/wf-review': reviewWorkflow,
  '/api/workflows/pr-security': securityWorkflow,
  '/api/workflows/report-nightly': reportWorkflow,
  '/api/cron': cronJobs,
  '/api/notifications': (url: URL) => notificationPage(notifications, url),
  '/api/runtimes': runtimes,
  '/api/setup': {
    needed: false,
    completed_at: '2026-11-20T09:00:00Z',
    how: 'finished',
    file: 'amaru.yaml',
    state_dir: '/home/amaru/amaru',
    overridden: [],
    problems: [],
  },
  '/api/settings/policy': {
    effective: {
      poll_interval: '1m',
      max_parallel: 2,
      paused: false,
      bot_login: 'amaru-bot',
      timezone: null,
      guard_enabled: false,
      guard_inputs: ['issue', 'review'],
      guard_on_error: 'block',
      guard_timeout: '30s',
    },
    stored: { max_parallel: 2, bot_login: 'amaru-bot' },
    // Hosts are on, and three tickets have their worktree on this machine:
    // the hint for 0 tickets at once says so.
    hosts_enabled: true,
    finishing: 3,
  },
  '/api/secrets': {
    secrets: [{ name: 'CONTEXT7_API_KEY', set_at: '2026-11-20T09:00:00Z', from_env: false }],
    suggested: [{ name: 'JIRA_TOKEN', in_env: false }],
  },
  '/api/accounts': accounts,
  '/api/mcp-servers': mcpServers,
  ...Object.fromEntries(mcpServers.map((s) => [`/api/mcp-servers/${s.id}`, s])),
  '/api/mcp-catalog': mcpCatalog,
  '/api/wanaku': wanaku,
  ...PLUGIN_ANSWERS,
  '/api/roles': roles,
  ...Object.fromEntries(roles.map((r) => [`/api/roles/${r.id}`, r])),
  '/api/profiles': profiles,
  '/api/resources': [],
  '/api/accounts/claude-work/login': signingIn,
  '/api/accounts/claude-work/status': { signed_in: false, detail: 'not signed in' },
  // Two sign-ins of one made-up person: the accounts page warns about them.
  '/api/accounts/default%3Aclaude/status': person,
  '/api/accounts/claude-x/status': person,
  ...Object.fromEntries(cronJobs.map((j) => [`/api/cron/${j.id}`, j])),
  '/api/cron/1/logs': cronLogs,
  '/api/projects/workflows': mappings,
  // Each ticket; its events only on the first fetch (limit without after),
  // polling fetches return an empty page.
  ...Object.fromEntries(
    [...tickets, ...forkTickets, ownReview].flatMap((t) => [
      [`/api/tickets/${t.id}`, t],
      [`/api/tickets/${t.id}/pending`, pending],
      [`/api/tickets/${t.id}/plan`, { plan: t.id === 1 ? TICKET_PLAN : null }],
      [`/api/tickets/${t.id}/follow-ups`, t.id === 2 ? followUps : noFollowUps],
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
  // The discussion (id 12) shows its conversation instead of the shared log.
  '/api/tickets/12/events': (url: URL) => {
    const noAfter = !url.searchParams.has('after')
    return noAfter ? discussionEvents : { events: [], has_more: false }
  },
}
