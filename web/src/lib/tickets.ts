// What the page may offer for a ticket. Pure functions; the daemon refuses
// anything it does not allow (src/actions.rs), these only hide what it would.

import type {
  Project,
  ProjectSettings,
  SelfReview,
  StateInfo,
  Ticket,
  TicketState,
  WaitingOn,
} from './api/types'

export type Group = 'active' | 'review' | 'blocked' | 'done' | 'cancelled'

/** Used until /api/info has answered; the same as the daemon's states. */
const FALLBACK: Record<TicketState, Group> = {
  QUEUED: 'active',
  WAITING: 'active',
  PREPARING: 'active',
  ANALYZING: 'active',
  PLANNING: 'active',
  IMPLEMENTING: 'active',
  CHECKING: 'active',
  SELF_REVIEW: 'active',
  PUBLISHING: 'active',
  ADDRESSING_REVIEW: 'active',
  AWAITING_REVIEW: 'review',
  BLOCKED: 'blocked',
  DONE: 'done',
  CANCELLED: 'cancelled',
}

/** The group of a state, from the daemon's own list when there is one. */
export function groupOf(state: TicketState, states?: StateInfo[]): Group {
  // Waiting for a dependency takes no worker slot, but the ticket goes on by
  // itself: it counts as in progress, not as awaiting review.
  if (state === 'WAITING') return 'active'
  const known = states?.find((s) => s.name === state)
  if (!known) return FALLBACK[state] ?? 'cancelled'
  if (known.terminal) return state === 'DONE' ? 'done' : 'cancelled'
  if (known.active) return 'active'
  return state === 'BLOCKED' ? 'blocked' : 'review'
}

/** Whether the state is terminal: done or cancelled. */
export function isFinished(state: TicketState, states?: StateInfo[]): boolean {
  const group = groupOf(state, states)
  return group === 'done' || group === 'cancelled'
}

/** `SELF_REVIEW` reads as "self review". */
export function stateLabel(state: string): string {
  return state.toLowerCase().replace(/_/g, ' ')
}

/** Whether the ticket awaits review while its pull request is still inside
 * the fork: `Ticket::fork_first_unpromoted` in src/ticket.rs. */
export function reviewInFork(t: Pick<Ticket, 'state' | 'fork_first' | 'data'>): boolean {
  return (
    t.state === 'AWAITING_REVIEW' &&
    t.fork_first &&
    !(t.data.goal === 'implement' && t.data.promotion?.upstream_pr != null)
  )
}

/** What a ticket's state badge reads: `review in fork` while it awaits your
 * review in the fork, else the state. */
export function badgeLabel(t: Pick<Ticket, 'state' | 'fork_first' | 'data'>): string {
  return reviewInFork(t) ? 'review in fork' : stateLabel(t.state)
}

export function isOpen(t: Pick<Ticket, 'state'>): boolean {
  return t.state !== 'DONE' && t.state !== 'CANCELLED'
}

const PUBLISHABLE_FROM: readonly TicketState[] = [
  'IMPLEMENTING',
  'CHECKING',
  'SELF_REVIEW',
  'PUBLISHING',
]

/** Whether the ticket stopped with committed work it has not published. */
export function canPublish(
  t: Pick<Ticket, 'state' | 'goal' | 'blocked_from' | 'branch' | 'answer_on_page'>,
): boolean {
  return (
    t.state === 'BLOCKED' &&
    !t.answer_on_page &&
    t.goal !== 'analyze' &&
    t.branch !== null &&
    t.blocked_from !== null &&
    PUBLISHABLE_FROM.includes(t.blocked_from)
  )
}

const CHECKS_AHEAD: readonly TicketState[] = [
  'IMPLEMENTING',
  'CHECKING',
  'SELF_REVIEW',
  'ADDRESSING_REVIEW',
]

/** Whether the ticket has checks ahead, or is blocked on failing ones. */
export function canSkipChecks(
  t: Pick<Ticket, 'state' | 'blocked_from'>,
  project?: Pick<ProjectSettings, 'checks'>,
): boolean {
  // A project without checks has nothing to skip.
  if (project && !project.checks.length) return false
  if (t.state === 'BLOCKED') return t.blocked_from === 'CHECKING'
  return CHECKS_AHEAD.includes(t.state)
}

/** Unblocking does not answer a workflow approval or required form. */
export function canUnblock(t: Pick<Ticket, 'state' | 'answer_on_page'>): boolean {
  return t.state === 'BLOCKED' && !t.answer_on_page
}

/** Whether retrying makes sense: cancelled, or active but not running. */
export function canRetry(t: Pick<Ticket, 'state'>): boolean {
  return t.state === 'CANCELLED' || isRetryableActive(t.state)
}

const ACTIVE_RETRYABLE: readonly TicketState[] = [
  'QUEUED',
  'PREPARING',
  'ANALYZING',
  'IMPLEMENTING',
  'CHECKING',
  'SELF_REVIEW',
  'PUBLISHING',
  'ADDRESSING_REVIEW',
]

function isRetryableActive(state: TicketState): boolean {
  return ACTIVE_RETRYABLE.includes(state)
}

/** What happens to guidance sent now, by the ticket's state. */
export function guideHint(t: Pick<Ticket, 'state' | 'pr_number' | 'answer_on_page'>): string {
  switch (t.state) {
    case 'BLOCKED':
      if (t.answer_on_page)
        return 'The ticket stays blocked until the workflow request is answered; the next agent step gets your directions.'
      return 'The ticket continues with your directions.'
    case 'AWAITING_REVIEW':
      return 'The agent follows them, the checks run, and the branch is pushed again.'
    case 'QUEUED':
    case 'WAITING':
    case 'PREPARING':
    case 'PLANNING':
      return 'The agent gets them with the issue when it starts.'
    case 'DONE':
      if (t.pr_number != null) return 'The pull request has merged; open a new issue instead.'
      return 'The agent will resume work with your directions.'
    case 'CANCELLED':
      return 'The agent will resume work with your directions.'
    default:
      return 'A running agent is stopped and resumed with them.'
  }
}

/**
 * When guidance sent now reaches an agent: at the daemon's next poll, or,
 * while the workflow waits for an answer on this page, after that answer.
 */
export function guideDelivery(t: Pick<Ticket, 'state' | 'answer_on_page'>): string {
  if (t.state === 'BLOCKED' && t.answer_on_page)
    return 'Your directions wait until the workflow request is answered on this page.'
  return 'The daemon picks them up at its next poll.'
}

/** `SameAgent` from the daemon reads as "same agent". */
export function selfReviewLabel(value: SelfReview): string {
  return {
    off: 'off',
    on: 'on, at the ticket’s level',
    adaptive: 'adaptive, assessed per change',
    same_agent: 'same agent',
    other_agent: 'another agent',
  }[value]
}

/**
 * Whether a person can still set the ticket's effort: only before it starts
 * implementing (`before_implementation` in src/actions.rs). The daemon refuses
 * it afterwards, so a running session is left alone.
 */
export function canSetEffort(state: TicketState): boolean {
  return state === 'QUEUED' || state === 'WAITING' || state === 'PREPARING' || state === 'PLANNING'
}

/** `2 of 3`, or the count alone when the limit is unknown. */
export function roundsText(done: number, max: number | undefined): string {
  return max === undefined ? String(done) : `${done} of ${max}`
}

/** The project file of a ticket, when the daemon still lists it. */
export function projectOf(
  projects: readonly Project[] | undefined,
  repo: string,
): ProjectSettings | undefined {
  return projects?.find((p) => p.repo.toLowerCase() === repo.toLowerCase())?.settings
}

/** The columns the daemon sorts a page of tickets by. */
export type SortKey = 'id' | 'updated' | 'state' | 'title'
export const SORT_KEYS: readonly SortKey[] = ['id', 'updated', 'state', 'title']
export const PAGE_SIZES = [25, 50, 100] as const
export const DEFAULT_PAGE_SIZE = 25

/** The ticket list's filters, page and order, as kept in the page's address. */
export interface TicketFilters {
  q?: string
  group?: Group | 'open'
  repo?: string
  agent?: string
  origin?: Ticket['origin']
  goal?: Ticket['goal']
  /** Only the tickets whose move is yours, or others'. */
  waiting_on?: WaitingOn
  page?: number
  per_page?: number
  sort?: SortKey
  dir?: 'asc' | 'desc'
}

const ALL_STATES: readonly TicketState[] = Object.keys(FALLBACK) as TicketState[]

/** The states a group filter stands for. */
export function groupStates(group: TicketFilters['group'], states?: StateInfo[]): TicketState[] {
  if (!group) return []
  const names = states?.map((s) => s.name) ?? ALL_STATES
  return names.filter((name) => {
    const g = groupOf(name, states)
    if (group === 'open') return g !== 'done' && g !== 'cancelled'
    return g === group
  })
}

/** The query string of `GET /api/tickets` for one page of `f`. */
export function ticketParams(f: TicketFilters, states?: StateInfo[]): string {
  const params = new URLSearchParams({
    page: String(f.page ?? 1),
    per_page: String(f.per_page ?? DEFAULT_PAGE_SIZE),
  })
  const groups = groupStates(f.group, states)
  if (groups.length) params.set('state', groups.join(','))
  for (const key of ['q', 'repo', 'agent', 'origin', 'goal', 'sort', 'dir'] as const) {
    const value = f[key]?.trim()
    if (value) params.set(key, value)
  }
  if (f.waiting_on) params.set('waiting_on', f.waiting_on)
  return params.toString()
}

/** The counters' groups from the daemon's counts. */
export function countsToGroups(
  byState: Partial<Record<TicketState, number>>,
  states?: StateInfo[],
): Record<Group, number> {
  const counts: Record<Group, number> = { active: 0, review: 0, blocked: 0, done: 0, cancelled: 0 }
  for (const [state, n] of Object.entries(byState) as [TicketState, number][]) {
    counts[groupOf(state, states)] += n
  }
  return counts
}
