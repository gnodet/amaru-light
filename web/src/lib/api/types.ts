// Shapes of the daemon's JSON API (src/web/*.rs). Field names follow the
// Rust structs; keep them in step.

export const TICKET_STATES = [
  'QUEUED',
  'WAITING',
  'PREPARING',
  'ANALYZING',
  'PLANNING',
  'IMPLEMENTING',
  'CHECKING',
  'SELF_REVIEW',
  'PUBLISHING',
  'AWAITING_REVIEW',
  'ADDRESSING_REVIEW',
  'DONE',
  'BLOCKED',
  'CANCELLED',
] as const

export type TicketState = (typeof TICKET_STATES)[number]
export type Goal = 'implement' | 'analyze' | 'review' | 'backport'
/** What a ticket's number names, as `Kind` in forge/src/issue.rs. A discussion
 * has its own `discussion` kind; `external:owner/name` names a foreign repo's item. */
export type Kind = 'github' | 'jira' | 'pull_request' | 'build' | 'discussion' | string
export type Origin = 'manual' | 'milestone' | 'autonomous' | 'adopted'
export type AdoptMode = 'babysit' | 'takeover'
export type RefKind = 'issue' | 'pull_request'

export interface ResolvedRef {
  kind: RefKind
  title: string
  author: string
  open: boolean
  /** The configured project's repository (`owner/name`). */
  repo?: string
  /** How the reference is named: `CAMEL-7`, or `owner/name#7`. */
  name?: string
  closes?: number[]
  /** Open PR numbers that address this issue the way its kind is referenced:
   * a closing keyword for a GitHub issue, the Jira key in the title or body,
   * or `Tests for` for a tickets_from issue. */
  existing_prs?: number[]
  /** Whether the daemon can push to at least one of existing_prs, so it can babysit it. */
  can_adopt?: boolean
  /**
   * True on positive evidence that adopting is not the daemon's own work, so the
   * babysit-or-takeover choice is real: a PR authored by another account, or an
   * issue whose existing pull requests live outside the daemon's own repository.
   * Drives the info box, not whether the selector is hidden.
   */
  external?: boolean
  /**
   * True on positive evidence that adopting is the daemon's own work, so babysit
   * is implicit and the selector is hidden: a PR authored by the daemon's own
   * account, or an issue whose existing pull requests are all on the daemon's own
   * repository. Stays false when ownership is unknown, keeping the selector.
   */
  own?: boolean
  /** Whether repo maintainers can push to the PR's head branch. */
  maintainer_can_modify?: boolean
  /** An unfinished ticket that already covers this issue or PR. */
  existing_ticket?: {
    id: number
    state: string
    /** The PR the ticket waits for a person to choose babysit or takeover for. */
    awaiting_mode?: number
    /** What decides that choice; missing when GitHub could not tell. */
    awaited_pr?: AwaitedPr
  }
}

/** The pull request a ticket asks babysit or takeover for (forge/src/lib.rs). */
export interface AwaitedPr {
  number: number
  url: string
  author: string
  /** Where its branch is. */
  head_repo: string
  /** Whether the daemon can push to its branch: `no_edits` when it has no access
   *  and the author allows no maintainer edits. */
  babysit: 'possible' | 'no_edits' | 'no_access' | 'closed'
}

export type FeedbackKind = 'review' | 'line_comment' | 'comment' | 'failed_check' | 'conflict'

export interface Feedback {
  id: string
  kind: FeedbackKind
  author: string
  body: string
  path: string | null
  line: number | null
  node_id?: string | null
  /** Its page on GitHub, when the daemon knows it. */
  url?: string | null
}

/** What the reviewers of a pull request decided together (`Decided` in src/ticket.rs). */
export type ReviewVerdict = 'waiting' | 'approved' | 'changes_requested'

export interface ReviewDecision {
  verdict: ReviewVerdict
  /** Every approval is of an older commit than the newest one. */
  outdated: boolean
}

/** A note in an approval, and what became of it (src/db/follow_ups.rs). */
export interface FollowUp {
  id: number
  at: string
  feedback: Feedback
  status: 'open' | 'fix' | 'opening' | 'issue' | 'dismissed'
  issue: string | null
  issue_url: string | null
  /** The title an issue for it starts with. */
  title: string
  /** The review round about it is over, whether or not the agent answered it. */
  round_over: boolean
}

export interface FollowUps {
  follow_ups: FollowUp[]
  /** Where an issue is opened: `owner/name`, or `Jira`; `null` without a project. */
  issues_in: string | null
  /** The pull request is open, so a note can be fixed in it. */
  can_fix: boolean
}

export interface Reply {
  thread_id: string
  body: string
}

export interface ReviewRound {
  feedback: Feedback[]
  replies: Reply[]
}

/** Fields only a `Goal::Implement` ticket carries, as `ImplementationData`
 * in src/ticket.rs. */
export interface ImplementationData {
  goal: 'implement'
  adopt_mode?: AdoptMode | null
  awaiting_mode?: number | null
  supersedes?: number | null
  /** What a ticket about a failed build works on. */
  build?: { name: string; issue: number | null }
  /** Work on the fork first and be promoted upstream; fixed once the workflow starts. */
  fork_first?: boolean
  /** How far promoting the work upstream got, from the first Promote attempt. */
  promotion?: Promotion | null
  /** The review ticket whose pull request this ticket adopted. */
  from_review?: number | null
}

/** As `Promotion` in src/ticket.rs: each number is saved as soon as it exists. */
export interface Promotion {
  /** The pull request inside the fork that the upstream one replaces. */
  fork_pr: number
  /** The upstream issue created for a ticket from a fork issue. */
  upstream_issue?: number | null
  upstream_pr?: number | null
  fork_pr_closed?: boolean
}

/** A `Goal::Analyze` ticket carries no extra fields. */
export interface AnalyzeData {
  goal: 'analyze'
}

/** What a `Goal::Review` ticket carries, as `ReviewData` in src/ticket.rs. */
export interface ReviewData {
  goal: 'review'
  /** Who opened the pull request; absent on reviews from before it was kept. */
  author?: string | null
  /** The ticket that adopted the pull request; the review ended then. */
  adopted_in?: number | null
}

/** The verdict a review went out with, as `Verdict` in forge/src/lib.rs. */
export type PostedVerdict = 'approve' | 'request_changes' | 'comment'

/** A round a review ticket posted, as `PostedRound` in src/lifecycle/pr_review.rs. */
export interface PostedRound {
  round: number
  /** The commit the reviewers read. */
  head: string
  verdict: PostedVerdict
  /** The review on GitHub; `null` when it is not known. */
  url: string | null
  /** Comments next to their lines; `null` on rounds from before it was kept. */
  lines: number | null
  at: string
}

/** Another unfinished ticket of the same pull request. */
export interface PullOwner {
  id: number
  goal: Goal
  state: TicketState
}

/** A `Goal::Backport` ticket carries no extra fields. */
export interface BackportData {
  goal: 'backport'
}

/** The goal-specific payload, as `TicketData` in src/ticket.rs. A discussion is
 * marked by its `kind`, not a goal, so it carries the default implement data. */
export type TicketData = ImplementationData | AnalyzeData | ReviewData | BackportData

/** A ticket with links, as `TicketView` in src/web/api.rs. */
export interface Ticket {
  id: number
  repo: string
  number: number
  key: string | null
  title: string
  body: string
  origin: Origin
  /** `Ticket::goal()`, which the view adds: the ticket stores it once, as
   * `data.goal`. */
  goal: Goal
  /** What `number` names, as `Kind` in src/ticket.rs, such as
   * `external:owner/name` or `fork:owner/name`. */
  kind: Kind
  state: TicketState
  reason: string | null
  branch: string | null
  base: string | null
  /** The repository the branch is pushed to when not the project's fork; the
   * pinned fork of a fork-first ticket. */
  push_to?: string | null
  /** The issues this ticket is stacked on, in order; empty when it is not. */
  stacked_on: number[]
  worktree: string | null
  session_id: string | null
  session_agent: string | null
  pr_number: number | null
  data: TicketData
  fix_rounds: number
  review_rounds: number
  blocked_at: string | null
  blocked_from: TicketState | null
  summary: string | null
  complete: boolean
  self_reviewed: boolean
  labels: string[]
  guard_rejected: string | null
  /** The reviewer's feedback the guard stopped the ticket on. */
  guard_held?: Feedback | null
  guard_allowed: string[]
  review: ReviewRound | null
  checks_skipped_by: string | null
  /** How much effort the ticket is worth, and why; absent until it is set. */
  effort?: Effort | null
  created_at: string
  updated_at: string
  reference: string
  issue_url: string
  pr_url: string | null
  branch_url: string | null
  agent: string | null
  /** The remote host the ticket runs on, by name; absent on the daemon's own
   *  machine. A finished ticket keeps it. */
  host?: string | null
  /** Blocked for a workflow approval or required form, answered only on the page. */
  answer_on_page: boolean
  /** The usage limit its next turn waits for; it goes on by itself. */
  waits_for_limit: UsageLimit | null
  /** Its rest after an error; it is tried again by itself. */
  waits_after_error: ErrorRest | null
  /** Its place in the queue for a worker slot; `null` when it does not wait. */
  waits_for_slot: SlotPlace | null
  /** When its review round starts at the latest, while it waits for reviewers to
   *  finish commenting (`review.quiet_period`); `null` when it does not wait. */
  waits_for_reviewers: string | null
  /** `null` unless the ticket works on a pull request that is open. */
  review_decision: ReviewDecision | null
  /** Works on the fork first and is promoted upstream (always, for a fork issue). */
  fork_first: boolean
  /** Why Promote cannot send the ticket on now; null when it can, or does not apply. */
  promote_refusal: string | null
  /** Why the ticket cannot switch between the fork and upstream now. */
  fork_first_refusal: string | null
  /** Whose move the ticket is, as `Ticket::waiting_on` in src/ticket.rs. */
  waiting_on: WaitingOn | null
  /** For a review ticket: who opened the pull request, and the rounds posted. */
  pr_review?: { author: string | null; rounds: PostedRound[] }
  /** On the page of one ticket: the other unfinished tickets of its pull request. */
  pull_owners?: PullOwner[]
}

/** The rest a ticket takes after an error (src/scheduler/rest.rs). */
export interface ErrorRest {
  /** How many errors there were in a row. */
  errors: number
  /** The last one. */
  error: string
  /** Whether that one came from no connection, which `errors` leaves out. */
  offline: boolean
  /** When the ticket is tried again. */
  until: string
  /** Whether what a reviewer says starts it earlier. */
  hears_reviewers: boolean
}

/** A place in the queue for a worker slot (src/scheduler/slots.rs). */
export interface SlotPlace {
  /** From 1: the one that gets the next free slot. */
  position: number
  waiting: number
}

/** An account without usage left (src/db/config.rs): no turn starts on it
 *  before `until`. */
export interface UsageLimit {
  /** The login, for `POST /api/usage-limits/clear`. */
  account: string
  name: string
  /** What the agent CLI said. */
  message: string
  hit_at: string
  /** `null` when the CLI did not say. */
  resets_at: string | null
  until: string
}

/** As `ReviewBy` in src/settings.rs. */
export type ReviewBy = 'me' | 'others'

/** Whose move a ticket is: a request is open for you, a discussion awaits
 * your next message, or its pull request waits for your review (in the
 * fork, or `review.by: me`) or for others'. */
export type WaitingOn = 'you' | 'others'

/** `GET /api/hosts` (`HostView` in src/host/hub.rs): a host that said hello
 *  since the daemon started. Empty when hosts are disabled. */
export interface HostView {
  name: string
  platform: string
  online: boolean
  /** The ticket that holds the host. */
  ticket: number | null
}

export interface TicketEvent {
  id: number
  at: string
  kind: string
  payload: Record<string, unknown>
  /** The workflow run and step it belongs to, if any. */
  run_id?: number | null
  step_id?: number | null
}

export interface TicketEvents {
  events: TicketEvent[]
  has_more: boolean
}

export interface Guidance {
  id: number
  at: string
  by: string
  text: string
  stopped: string | null
}

export interface CheckSkip {
  id: number
  at: string
  by: string
}

/** What the ticket's agent has not received yet. */
export interface Pending {
  guidance: Guidance[]
  check_skips: CheckSkip[]
}

/** `GET /api/tickets/{id}/plan`: the plan the plan phase wrote, if the worktree still holds it. */
export interface Plan {
  plan: string | null
}

/** Who decided a ticket's effort level (`EffortSource`). */
export type EffortSource = 'default' | 'user' | 'triage' | 'rules' | 'escalated'

/** What the adaptive self review made of the actual change (`ReviewEffort`). */
export interface ReviewEffort {
  level: EffortLevel
  reasons?: string[]
  skipped?: boolean
}

/** A ticket's effort level and why it has it (`Effort`, flattened on the ticket). */
export interface Effort {
  level: EffortLevel
  /** Whether the ticket plans before implementing; absent until assessed. */
  plan_needed?: boolean | null
  source: EffortSource
  reasons?: string[]
  /** The levels the ticket left behind as it escalated. */
  escalations?: EffortLevel[]
  review?: ReviewEffort | null
}

export type SelfReview = 'off' | 'same_agent' | 'other_agent' | 'on' | 'adaptive'

/** Whose comments the agent reads as context; review rounds only ever act on the reviewers (`CommentTrust` in src/settings.rs). */
export type CommentTrust = 'trusted' | 'anyone'

/** Whether a phase runs: `Adaptive` in src/settings.rs. */
export type PlanMode = 'off' | 'on' | 'adaptive'
/** How much effort a ticket is worth, lowest first. */
export type EffortLevel = 'lite' | 'balanced' | 'max'
export type EffortPhase = 'plan' | 'implement' | 'review'

/** How a project scales its effort (`EffortSettings`); left-out lists are empty. */
export interface EffortSettings {
  default: EffortLevel
  max: EffortLevel
  /** The agent that judges a ticket's effort. */
  triage?: string | null
  escalate: boolean
  risk_paths?: string[]
  agents?: Partial<Record<EffortPhase, Partial<Record<EffortLevel, string>>>>
}

/** What a project does with the tickets of another repository. */
export type TicketsWork = 'tests' | 'implement'

export type Reaction = 'off' | 'thumbs_up' | 'eyes' | 'heart' | 'rocket' | 'hooray' | 'laugh'

/** A project's check. Durations as the settings write them: `45m`. */
export interface CheckSettings {
  name: string
  run: string
  timeout: string
  remote: boolean
}

export interface JiraSettings {
  url: string
  project: string
  token_env: string
  user: string | null
  jql: string | null
  comment: boolean
  /** Jira users whose comments reach the agent; `review.reviewers` are GitHub's. */
  trusted_users: string[]
}

/** How a project reviews the pull requests people open (`PrReviewSettings`). */
export interface PrReviewSettings {
  enabled: boolean
  /** Any of these; empty takes every pull request opened from then on. */
  labels: string[]
  /** Any of these logins; empty does not look at who was asked to review. */
  requested_from: string[]
  /** Runtimes and profiles, in order; empty is the project's review agent. */
  agents: string[]
  max_rounds: number | 'unlimited'
  /** How long the next round waits for the author to stop answering and
   *  pushing: `10m`; `0` never. */
  quiet_period: string
  /** The most reviews at work at once; absent: no limit. */
  max_open?: number
  verdict: boolean
  /** What the reviewers may do while they read the pull request. */
  access: 'read_only' | 'full'
  footers: ReviewFooters
  /** Also review the pull requests Amaru opens; needs the daemon's reviewing
   *  account (`review_token_env`). */
  own: boolean
}

/** Which merged pull requests go to other branches too, as `BackportSettings`. */
export interface BackportSettings {
  enabled: boolean
  /** What comes before the branch in a label, such as `backport/`. */
  label_prefix: string
}

/** What a review ends with, by its verdict; empty adds nothing. */
export interface ReviewFooters {
  approve: string
  request_changes: string
  comment: string
}

/** Someone a commit names: a GitHub login, or a name and an address. */
export type Person = string | { name: string; email: string }

/** Who a project's commits are by (`AttributionSettings`). */
export interface AttributionSettings {
  /** Null leaves it to the Git settings of the machine: the bot. */
  author: Person | null
  co_authors: Person[]
}

/** A project's settings, with every default filled in (`ProjectSettings`). */
export interface ProjectSettings {
  repo: string
  base_branch: string
  fork: string | null
  branch_prefix: string
  /** Delete the pushed branch once its pull request merges. */
  delete_merged_branches: boolean
  jira: JiraSettings | null
  tickets_from: string | null
  /** What the work on a `tickets_from` ticket is; absent means `tests`. */
  tickets_work?: TicketsWork
  intake: {
    labels: string[]
    assignee: string | null
    skip_labels: string[]
    priority_labels: string[]
    analyze_label: string | null
    /** Watch the builds of the base branch; the workflow for broken builds says what comes of one that fails. */
    broken_builds: boolean
    /** Also take tickets from the fork's issues. Needs `fork`. */
    fork_issues?: boolean
  }
  agent: string
  step_timeout: string
  idle_timeout: string
  /** Refuse accounts open to any project and default sign-ins. */
  own_accounts_only?: boolean
  checks: CheckSettings[]
  max_fix_rounds: number
  review: {
    self: SelfReview
    reviewer_agent: string | null
    respond: boolean
    reviewers: string[]
    comments: CommentTrust
    max_rounds: number
    fix_ci: boolean
    resolve_threads: boolean
    reaction: Reaction
    rerequest: boolean
    /** How long single comments wait for more before a round starts: `10m`; `0` never. */
    quiet_period: string
    /** Who reviews the pull requests in the project's repository: only
     * changes what the page lists as waiting for you. */
    by: ReviewBy
  }
  workspace: { keep_blocked: string; clean?: CleanSettings | null }
  plan?: PlanMode
  /** Absent while nothing in it is set. */
  effort?: EffortSettings
  /** Absent while nothing in it is set. */
  pr_review?: PrReviewSettings
  /** Absent while nothing in it is set. */
  attribution?: AttributionSettings
  /** Absent while nothing in it is set. */
  backport?: BackportSettings
  /** When work done on the fork first is promoted upstream; absent: it is not. */
  promote?: 'on_ready'
}

/** How a project frees the build output of the worktrees it keeps (`workspace.clean`). */
export interface CleanSettings {
  run: string
  timeout: string
  after: string
}

/** A runtime in effect; only the names of its environment variables. */
export interface AgentConfig {
  driver: string
  command: string
  args: string[]
  env_names: string[]
  setup: string[][]
  /** The id of the instructions resource its CLI gets. */
  instructions: string | null
  install: string[] | null
}

export interface GuardSettings {
  enabled: boolean
  command: string
  config: string | null
  inputs: string[]
  on_error: 'block' | 'allow'
  timeout: string
}

/** Wanaku, the MCP gateway every agent reaches its MCP servers through. */
export interface WanakuSettings {
  enabled: boolean
  api_url: string
  mcp_url: string
  ui_port: number
  ui_url: string | null
  namespace: string
}

export interface DaemonSettings {
  state_dir: string
  poll_interval: string
  max_parallel: number
  /** No step that takes a worker starts on any machine. */
  paused: boolean
  /** Unfinished tickets whose worktree is on the daemon's machine: at
   *  `max_parallel: 0` it still finishes them, one at a time. */
  finishing: number
  gh: string
  /** The GitHub instance: github.com, or a GitHub Enterprise host. */
  github_host: string
  bot_login: string | null
  /** The IANA time zone of dates and times; null: the browser's. */
  timezone: string | null
  web: { enabled: boolean; listen: string }
  guard: GuardSettings
  wanaku: WanakuSettings
  agents: Record<string, AgentConfig>
}

export interface Project {
  repo: string
  fork: string | null
  jira: string | null
  tickets_from: string | null
  base_branch: string
  agent: string
  /** What `agent` stands for: its role, runtime, model and account. */
  agent_detail: AgentOption
  configured_agent: string
  /** Takes only accounts limited to it. */
  own_accounts_only: boolean
  labels: string[]
  analyze_label: string | null
  assignee: string | null
  checks: string[]
  self_review: SelfReview
  reviewers: string[]
  waiting_for_sign_in: string[]
  /** Limits of the accounts its agents use. */
  usage_limits: UsageLimit[]
  /** Where each of the project's agents stands, by agent name: the daemon's
   *  machine (`local`) first, then every online host. */
  agent_places: Record<string, AgentPlace[]>
  /** Whether the Jira token's environment variable is set; never the token. */
  jira_token_set: boolean
  settings: ProjectSettings
  /** The last access check since the daemon started, or `null`. */
  access: AccessReport | null
}

/** One place an agent may be signed in (src/web/api.rs): the daemon's own
 *  machine, named `local`, or a connected host, named after the host. */
export interface AgentPlace {
  name: string
  ready: boolean
  /** What the last check said; absent when it has not run yet. */
  detail?: string
}

/** `POST /api/projects/{owner}/{name}/access` (src/access.rs): whether the
 *  daemon can read the repository, push, act as the bot and sign in to Jira.
 *  Ids: `github:repo`, `github:push`, `github:bot`, `jira`. */
export interface AccessReport {
  checked_at: string
  checks: SetupCheck[]
}

export interface Readiness {
  ready: boolean
  detail: string
  checked_at: string
}

export interface StateInfo {
  name: TicketState
  active: boolean
  terminal: boolean
}

export interface Info {
  version: string
  /** The commit the daemon was built from, when the build says so. */
  revision: string | null
  poll_interval_seconds: number
  max_parallel: number
  bot_login: string | null
  projects: Project[]
  agents: Record<string, Readiness>
  usage_limits: UsageLimit[]
  agent_names: string[]
  /** Profiles first, then the runtimes with their default sign-in. */
  agent_options: AgentOption[]
  states: StateInfo[]
  daemon: DaemonSettings
  sources: Sources
  /** The page should lead to the setup. */
  setup_needed: boolean
  /** While Wanaku is on: where its Admin UI is, for the link (see wanakuUiUrl). */
  wanaku: WanakuUi | null
}

export interface Claimed {
  outcome: 'queued' | 'exists'
  ticket: Ticket
}

/** A sign-in or install command run by the daemon. */
export interface LoginView {
  running: boolean
  output: string
  exit: string | null
  started_at: string
}

export interface LoginStatus {
  signed_in: boolean | null
  detail: string
  /** As whom, when the CLI tells (`Identity` in src/agent/cli.rs). */
  email?: string
  organization?: string
  plan?: string
  /** Signed in with an API key, and its last four characters. */
  api_key?: boolean
  key_end?: string
}

export type Driver = 'claude' | 'codex' | 'bob' | 'opencode' | 'omp' | 'kimi' | 'grok'

/** Why an install failed, and what to do (`Diagnosis` in src/install.rs). */
export interface Diagnosis {
  kind: 'permission' | 'network' | 'npm_missing' | 'bun_missing' | 'not_on_path' | 'failed'
  summary: string
  hint: string
}

/** A runtime (src/web/runtimes.rs). */
export interface Runtime {
  name: string
  driver: Driver
  provider: string
  command: string
  path: string | null
  installed: boolean
  version: string | null
  install_command: string | null
  uninstall_command: string | null
  install: LoginView | null
  diagnosis: Diagnosis | null
  install_notice: string | null
  used_by: { projects: string[]; profiles: string[] }
  config: {
    args: string[]
    env_names: string[]
    setup: string[][]
    /** The id of an instructions resource. */
    instructions: string | null
    /** The self-hosted endpoint of an OpenCode runtime. */
    endpoint?: Endpoint | null
  }
}

/** A known CLI without a runtime: it can be installed, but runs no agent until added. */
export interface AvailableRuntime extends Runtime {
  package: string | null
}

export interface Runtimes {
  configured: Runtime[]
  available: AvailableRuntime[]
}

export interface InstallResult {
  view: LoginView
  diagnosis: Diagnosis | null
}

export type SignInMethod = 'browser' | 'api_key'

/** A provider account, or a runtime's default sign-in (src/web/accounts.rs). */
export interface Account {
  id: string
  name: string
  builtin: boolean
  driver: Driver
  provider: string
  method: SignInMethod | null
  runtime: string
  variable: string | null
  login_command: string | null
  key_login_command: string | null
  logout_command: string | null
  login: LoginView | null
  used_by: string[]
  /** Projects it may run on; empty: any project. */
  projects: string[]
  created_at: string | null
  /** Set instead of the rest when no runtime of its driver is defined. */
  error?: string
}

export type FileAccess = 'read_only' | 'read_write'
export type CommandAccess = 'none' | 'project_checks' | 'any'

export interface Evaluation {
  quality: string[]
  deliverables: string[]
  review: string[]
  success: string[]
}

/** What an operator writes about a role (`RoleSpec`). */
export interface RoleSpec {
  name: string
  description: string
  responsibilities: string[]
  outcomes: string[]
  boundaries: string[]
  instructions: string
  guidelines: string
  principles: string
  capabilities: string[]
  files: FileAccess
  commands: CommandAccess
  constraints: string[]
  approvals: string[]
  evaluation: Evaluation
}

export interface Role extends RoleSpec {
  id: string
  builtin: boolean
  resources: string[]
  /** The MCP servers the role makes available, by id. */
  mcp_servers: string[]
  created_at: string
  updated_at: string
}

export type ResourceKind = 'skill' | 'instructions' | 'playbook' | 'knowledge'

export interface ResourceSpec {
  kind?: ResourceKind
  name: string
  description: string
  content: string
  source?: string | null
  note?: string | null
}

export interface Resource {
  id: string
  kind: ResourceKind
  name: string
  description: string
  version: number
  content: string
  source: string | null
  used_by: string[]
  created_at: string
  updated_at: string
}

export interface ResourceVersion {
  version: number
  content: string
  source: string | null
  note: string | null
  at: string
}

export type McpTransport = 'stdio' | 'http'

/** A server as the form sends it (`McpServerSpec` in src/mcp.rs). Values name secrets with `${NAME}`. */
export interface McpServerSpec {
  name: string
  description: string
  transport: McpTransport
  command: string
  args: string[]
  url: string
  env: Record<string, string>
  headers: Record<string, string>
  docs_url: string | null
  enabled: boolean
}

export interface McpTest {
  ok: boolean
  at: string
  millis: number
  tools: string[]
  error: string | null
}

export interface McpServer extends McpServerSpec {
  id: string
  /** The catalog entry it was added from: its transport and address stay. */
  catalog: string | null
  last_test: McpTest | null
  /** Role ids that make it available. */
  roles: string[]
  /** `role X` and `profile Y`. */
  used_by: string[]
  /** Secrets it names that are not set: it does not start until they are. */
  missing_secrets: string[]
  /** While Wanaku is on: how the server reaches agents through it. */
  gateway?: McpGateway
  created_at: string
  updated_at: string
}

/**
 * How a server reaches agents while Wanaku is on. `unsupported`: Wanaku
 * cannot forward it (stdio); `unknown`: Wanaku did not answer; `missing`: it
 * has no forward yet; `unavailable`: Wanaku could not list its tools.
 */
export interface McpGateway {
  state: 'disabled' | 'unsupported' | 'unknown' | 'missing' | 'available' | 'unavailable'
  /** Why, or the tools Wanaku skipped because another server has their names. */
  message?: string | null
}

export interface McpCatalogSecret {
  name: string
  required: boolean
  help: string
  set: boolean
}

export interface McpCatalogEntry {
  key: string
  name: string
  description: string
  transport: McpTransport
  address: string
  docs_url: string
  secrets: McpCatalogSecret[]
  added: boolean
}

/** A server a profile adds, or a role's server it switches off; `project` null for every project. */
export interface ProfileMcpServer {
  server: string
  project: string | null
  active: boolean
}

export interface ProfileResource {
  resource: string
  project: string | null
  active: boolean
}

/** How hard a profile's model thinks; not the ticket's effort level. */
export type ReasoningEffort = 'low' | 'medium' | 'high' | 'xhigh' | 'max'

export interface ProfileSpec {
  name: string
  role: string
  runtime: string
  model: string | null
  reasoning_effort: ReasoningEffort | null
  account: string | null
  resources: ProfileResource[]
  mcp_servers: ProfileMcpServer[]
}

export interface Profile extends ProfileSpec {
  id: string
  /** `profile:<id>`, what projects and tickets store. */
  key: string
  role_name: string | null
  account_name: string | null
  /** The projects and workflows that name it, and the unfinished tickets on it. */
  used_by: string[]
  created_at: string
  updated_at: string
}

/** An agent a project or ticket can choose: a profile or a runtime. */
export interface AgentOption {
  key: string
  label: string
  kind: 'profile' | 'runtime' | 'unknown'
  role?: string | null
  runtime?: string
  model?: string | null
  account?: string | null
  /** The account's id, or `default:<runtime>`. */
  account_id?: string
  /** Projects its account may run on; empty: any project. */
  projects?: string[]
  /** A profile's reasoning effort, when it sets one. */
  reasoning_effort?: ReasoningEffort | null
  /** Whether the driver applies the effort; false means it has no effect. */
  reasoning_effort_applies?: boolean
}

export interface Deleted {
  deleted: string
}

export type WorktreeUsage = 'active' | 'blocked' | 'leftover'

/** A worktree on disk; its size comes apart, from `worktreeSizeQuery`. */
export interface Worktree {
  repo: string
  path: string
  ticket: number | null
  reference: string | null
  state: TicketState | null
  usage: WorktreeUsage
  /** Its build output, when its project sets `workspace.clean`; on the daemon's machine or a host. */
  build: WorktreeBuild | null
  /** The remote host it is on; `null` for the daemon's machine. */
  host: string | null
}

export interface WorktreeBuild {
  /**
   * Waiting for review, blocked, or its job waits for a worker slot, and not
   * freed since its ticket last changed.
   */
  cleanable: boolean
  /** Freed, and nothing happened on the ticket since: the worktree is still clean. */
  freed: boolean
  /** When its build output was last freed, even if the ticket built again since. */
  cleaned_at: string | null
}

export interface DiskSpace {
  size_bytes: number
  free_bytes: number
}

/** A remote host on the Disk page. */
export interface HostDisk {
  name: string
  /** Whether its worktrees and disk could be read. */
  available: boolean
  disk: DiskSpace | null
  /** Why it is unavailable. */
  error: string | null
}

export interface Worktrees {
  worktrees: Worktree[]
  /** The daemon's machine. */
  disk: DiskSpace | null
  /** Each remote host the daemon knows; empty with hosts off. */
  hosts: HostDisk[]
}

export interface WorktreeSize {
  path: string
  host: string | null
  bytes: number
}

export interface Removed {
  repo: string
  path: string
  /** `null` when it could not be measured. */
  bytes: number | null
  error: string | null
}

/** A worktree whose build output was freed, or would be in a dry run, or failed. */
export interface Freed {
  repo: string
  path: string
  ticket: number
  reference: string
  /** Freed; in a dry run, the whole worktree (an upper bound). `null` when it could not be measured. */
  bytes: number | null
  error: string | null
  /** The remote host it is on; `null` for the daemon's machine. */
  host: string | null
}

/** A host whose build output a request could not free: offline, or lost during the pass. */
export interface BuildOffline {
  host: string
  error: string
  /** The worktrees the request named there. */
  worktrees: string[]
}

export interface BuildFreed {
  freed: Freed[]
  failed: Freed[]
  offline: BuildOffline[]
  /** The bytes freed whose size is known. */
  freed_bytes: number
  /** How many worktrees freed have no known size. */
  unknown_sizes: number
  dry_run: boolean
}

export interface Cleaned {
  deleted: Removed[]
  failed: Removed[]
  /** The bytes of the worktrees deleted whose size is known. */
  freed_bytes: number
  /** How many worktrees deleted have no known size. */
  unknown_sizes: number
}

/** One page of `GET /api/tickets?page=…`. */
export interface TicketPage {
  tickets: Ticket[]
  total: number
  page: number
  per_page: number
}

/** `GET /api/tickets/counts`: every ticket by state, unfinished ones by agent. */
export interface TicketCounts {
  by_state: Partial<Record<TicketState, number>>
  total: number
  by_agent: Record<string, number>
  /** Tickets whose move is yours (`waiting_on=you`). */
  waiting: number
  /** Tickets awaiting someone else's review (`waiting_on=others`). */
  waiting_others: number
}

/** An event of one of a project's tickets. */
export interface ProjectEvent extends TicketEvent {
  ticket_id: number
  reference: string
  title: string
}

export interface ProjectEvents {
  events: ProjectEvent[]
  /** Ask with `before` set to this for older events; null at the oldest. */
  next_before: number | null
}

/** Where the effective settings came from (`Sources` in src/settings/stored.rs). */
export interface Sources {
  file: string | null
  /** The runtimes, projects and policy keys the file still declares. */
  declared: string[]
  overridden: string[]
  problems: string[]
}

/** `GET /api/setup`. */
export interface SetupState {
  needed: boolean
  completed_at: string | null
  how: 'finished' | 'skipped' | 'existing' | null
  file: string | null
  state_dir: string
  overridden: string[]
  problems: string[]
}

export type CheckStatus = 'ok' | 'warn' | 'fail' | 'off'

/** One check of `GET /api/setup/checks` (src/diagnostics.rs). */
export interface SetupCheck {
  id: string
  label: string
  status: CheckStatus
  detail: string
}

export interface SetupChecks {
  ready: boolean
  checks: SetupCheck[]
}

/** `GET /api/setup/repo?name=`: a repository as the daemon's account sees it. */
export interface RepoLookup {
  repo: string
  default_branch: string | null
  permission: string | null
  private: boolean
  url: string
}

/** The daemon-wide settings the page may change; absent keys keep their defaults. */
export interface Policy {
  poll_interval?: string
  max_parallel?: number
  paused?: boolean
  bot_login?: string
  timezone?: string
  guard_enabled?: boolean
  guard_inputs?: string[]
  guard_on_error?: 'block' | 'allow'
  guard_timeout?: string
}

/** `PUT /api/settings/policy`: absent keys stay as they are, null gives one its default. */
export type PolicyChanges = { [K in keyof Policy]: Policy[K] | null }

/** `GET /api/settings/policy`. */
export interface PolicyView {
  effective: {
    poll_interval: string
    max_parallel: number
    paused: boolean
    bot_login: string | null
    timezone: string | null
    guard_enabled: boolean
    guard_inputs: string[]
    guard_on_error: 'block' | 'allow'
    guard_timeout: string
  }
  stored: Policy
  /** Hosts are on, so the daemon may take no new ticket of its own. */
  hosts_enabled: boolean
  /** Unfinished tickets whose worktree is on the daemon's machine. */
  finishing: number
}

export interface SecretInfo {
  name: string
  set_at: string
  /** The daemon's environment sets it too, and wins. */
  from_env: boolean
}

export interface Secrets {
  secrets: SecretInfo[]
  suggested: { name: string; in_env: boolean }[]
}

/** A runtime as the page sends it (`NewRuntime` in src/web/config.rs). */
export interface RuntimeSpec {
  name?: string
  driver: Driver
  /** On a change, what is left out stays as it is. */
  command?: string
  args?: string[]
  /** On a change, only the variables to set, or to remove with `null`. */
  env?: Record<string, string | null>
  setup?: string[][]
  /** Left out keeps the stored one; `null` removes it. */
  endpoint?: Endpoint | null
  /** The id of an instructions resource, left out or `null` as for `endpoint`. */
  instructions?: string | null
}

/** A self-hosted, OpenAI-compatible endpoint (`EndpointSettings` in src/settings.rs). */
export interface Endpoint {
  url: string
  /** The variable (a secret) that holds the key; none for an endpoint without one. */
  key_env?: string | null
  models: string[]
  /** Profiles name its models as `<provider>/<model>`. */
  provider?: string
}

/**
 * A project as the page sends it; left-out fields keep their defaults.
 * `accounts` are limited to the project in the same transaction.
 */
export type ProjectSpec = {
  repo: string
  agent: string
  accounts?: string[]
} & Partial<Omit<ProjectSettings, 'repo' | 'agent'>>

// --- Cost tracking ---

export interface CostSummary {
  total_cost_usd: number
  total_input_tokens: number
  total_output_tokens: number
  total_cache_tokens: number
  total_turns: number
  total_duration_secs: number
  session_count: number
}

export interface CostBreakdown {
  key: string
  total_cost_usd: number
  total_input_tokens: number
  total_output_tokens: number
  total_cache_tokens: number
  total_turns: number
  total_duration_secs: number
  session_count: number
}

export interface SessionCost {
  id: number
  ticket_id: number | null
  repo: string
  runtime: string
  agent_profile: string | null
  model: string | null
  input_tokens: number | null
  output_tokens: number | null
  cache_tokens: number | null
  cost_usd: number | null
  turns: number | null
  duration_secs: number
  created_at: string
}

/** Costs of one agent profile. `profile_id` is null for turns run without
 * a profile; `name` is null when the profile was deleted. */
export interface ProfileBreakdown extends CostSummary {
  profile_id: string | null
  name: string | null
  /** The profile's role, which tells apart profiles with the same name; null with `name`. */
  role: string | null
}

/** Costs over a period, for every project or the one asked for. */
export interface CostsOverview {
  summary: CostSummary
  by_project: CostBreakdown[]
  by_profile: ProfileBreakdown[]
  by_model: CostBreakdown[]
  by_runtime: CostBreakdown[]
}

export interface TicketCostView {
  summary: CostSummary
  sessions: SessionCost[]
}

// --- Cron jobs ---

export interface CronLogSummary {
  started_at: string
  finished_at: string | null
  exit_code: number | null
}

export interface CronJob {
  id: number
  name: string
  schedule: string
  type: 'shell' | 'session'
  config: Record<string, unknown>
  enabled: boolean
  created_at: string
  updated_at: string
  last_run: CronLogSummary | null
  /** When it runs next; null when paused. */
  next_run: string | null
}

export interface CronLog {
  id: number
  job_id: number
  started_at: string
  finished_at: string | null
  exit_code: number | null
  stdout: string | null
  stderr: string | null
}

export interface CronJobSpec {
  name: string
  schedule: string
  type: 'shell' | 'session'
  config: Record<string, unknown>
  enabled?: boolean
}

/** Where Wanaku's Admin UI is: its whole address, or its port on the page's host. */
export interface WanakuUi {
  ui_port: number
  ui_url: string | null
}

/** What Wanaku found behind its forwards (src/wanaku/manage.rs). */
export type WanakuKind = 'tools' | 'resources' | 'prompts'

/** A tool, a resource or a prompt; its texts come from the server that has it. */
export interface WanakuEntry {
  name: string
  namespace: string
  description: string
  /** Whether agents can see and use it. */
  enabled: boolean
  /** The forward it came from; null for one Wanaku has of its own. */
  forward: string | null
  /** The address of a resource. */
  uri: string | null
  mime_type: string | null
  /** The JSON schema of a tool. */
  input_schema: unknown
  /** What a prompt asks for. */
  arguments: { name: string; description: string; required: boolean }[]
}

/** An MCP server Wanaku passes calls on to. */
export interface WanakuForward {
  name: string
  address: string
  namespace: string
  available: boolean
  /** Why its server did not answer, or the names Wanaku skipped. */
  status: string | null
  /** Amaru made it from an MCP server, whose id is its name. */
  managed: boolean
}

export type WanakuForwardSpec = Pick<WanakuForward, 'name' | 'address' | 'namespace'>

export interface WanakuInventory {
  /** The namespace the agents use; they see nothing of the others. */
  namespace: string
  namespaces: string[]
  tools: WanakuEntry[]
  resources: WanakuEntry[]
  prompts: WanakuEntry[]
  forwards: WanakuForward[]
}

/** What a notification asks of the user (src/notify.rs). */
export type Severity = 'action_required' | 'error' | 'success' | 'info'

/** Something the user should know (src/db/notifications.rs). */
export interface Notification {
  id: number
  subject: string
  source: string
  /** `review`, `blocked`, `sign_in`…; a newer daemon may send others. */
  kind: string
  /** A {@link Severity}; a newer daemon may send others. */
  severity: string
  title: string
  description: string | null
  ticket_id: number | null
  run_id: number | null
  step_id: number | null
  cron_job_id: number | null
  repo: string | null
  /** How many times it happened. */
  count: number
  created_at: string
  updated_at: string
  read_at: string | null
  resolved_at: string | null
}

export type NotificationFilter = 'all' | 'action_required' | 'errors' | 'activity'

export interface NotificationPage {
  /** Newest first. */
  notifications: Notification[]
  /** Asks for older ones; null when there are none. */
  next_before: number | null
  /** All that nobody read, whatever the filter. */
  unread: number
}

/** What one agent cost in a period: a profile, or a bare runtime, on a model. */
export interface AgentCost {
  /** Null for a bare runtime and for a deleted profile. */
  profile: string | null
  runtime: string
  model: string | null
  usd: number
  sessions: number
  /** Sessions whose CLI does not say what they cost. */
  unpriced: number
}

export interface CostlyTicket {
  ticket_id: number
  reference: string
  title: string
  url: string
  usd: number
}

/** What the bot did in a period. Times are in seconds, one per ticket or stop. */
export interface Insights {
  merged: number
  /** Merged tickets that never stopped, and that nobody guided or tried again. */
  unattended: number
  /** The ids of the tickets cancelled. */
  cancelled: number[]
  /** How often a ticket stopped for a person. */
  blocked: number
  /** Null for stops from before their reason was recorded. */
  blocks: { reason: string | null; count: number }[]
  answers_secs: number[]
  pull_request_secs: number[]
  merged_secs: number[]
  checks_first_time: { passed: number; of: number }
  time_secs: { agent: number; checks: number; person: number; other: number }
  cost: { usd: number; sessions: number; unpriced: number; cancelled_usd: number }
  agents: AgentCost[]
  costly: CostlyTicket[]
}
