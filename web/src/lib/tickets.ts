// What the page may offer for a ticket. Pure functions; the daemon refuses
// anything it does not allow (src/actions.rs), these only hide what it would.

import type {
  Project,
  ProjectSettings,
  SelfReview,
  StateInfo,
  Ticket,
  TicketState,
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

/** `SELF_REVIEW` reads as "self review". */
export function stateLabel(state: string): string {
  return state.toLowerCase().replace(/_/g, ' ')
}

export function isOpen(t: Pick<Ticket, 'state'>): boolean {
  return t.state !== 'DONE' && t.state !== 'CANCELLED'
}

/** A discussion: a conversation with the agent, with no forge issue or PR. It
 * is marked by its kind, not a goal. */
export function isDiscussion(t: Pick<Ticket, 'kind'>): boolean {
  return t.kind === 'discussion'
}

/** Whether the "Resolve" action applies: an open discussion the user can end. */
export function canResolve(t: Pick<Ticket, 'state' | 'kind'>): boolean {
  return isDiscussion(t) && isOpen(t)
}

const PUBLISHABLE_FROM: readonly TicketState[] = [
  'IMPLEMENTING',
  'CHECKING',
  'SELF_REVIEW',
  'PUBLISHING',
]

/** Whether the ticket stopped with committed work it has not published. */
export function canPublish(
  t: Pick<Ticket, 'state' | 'goal' | 'kind' | 'blocked_from' | 'branch' | 'answer_on_page'>,
): boolean {
  return (
    t.state === 'BLOCKED' &&
    !t.answer_on_page &&
    !isDiscussion(t) &&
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
  t: Pick<Ticket, 'state' | 'blocked_from' | 'kind'>,
  project?: Pick<ProjectSettings, 'checks'>,
): boolean {
  // A discussion changes no code and runs no checks.
  if (isDiscussion(t)) return false
  // A project without checks has nothing to skip.
  if (project && !project.checks.length) return false
  if (t.state === 'BLOCKED') return t.blocked_from === 'CHECKING'
  return CHECKS_AHEAD.includes(t.state)
}

/** Unblocking does not answer a workflow approval or required form. */
export function canUnblock(t: Pick<Ticket, 'state' | 'answer_on_page'>): boolean {
  return t.state === 'BLOCKED' && !t.answer_on_page
}

/** Whether retrying makes sense: cancelled, or active but not running. A
 * discussion is reopened by sending it a message, not retried, so it never
 * offers Retry (which would otherwise send it through the prepare step). */
export function canRetry(t: Pick<Ticket, 'state' | 'kind'>): boolean {
  if (isDiscussion(t)) return false
  return t.state === 'CANCELLED' || isRetryableActive(t.state)
}

const ACTIVE_RETRYABLE: readonly TicketState[] = [
  'QUEUED',
  'PREPARING',
  'ANALYZING',
  'PLANNING',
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
export function guideHint(
  t: Pick<Ticket, 'state' | 'pr_number' | 'kind' | 'answer_on_page'>,
): string {
  if (isDiscussion(t)) {
    return t.state === 'AWAITING_REVIEW'
      ? 'The agent reads your message and replies.'
      : 'The agent replies when it finishes the current turn.'
  }
  switch (t.state) {
    case 'BLOCKED':
      if (t.answer_on_page) return 'The ticket stays blocked and keeps your directions.'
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
    return 'The next agent step gets them once the workflow request is answered on this page.'
  return 'The daemon picks them up at its next poll.'
}

/** `SameAgent` from the daemon reads as "same agent". */
export function selfReviewLabel(value: SelfReview): string {
  return { off: 'off', same_agent: 'same agent', other_agent: 'another agent' }[value]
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
  /** The ticket kind, used to pin the Discussions page to `discussion`. */
  kind?: Ticket['kind']
  /** Only tickets whose workflow run waits for your answer. */
  waiting?: boolean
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
  for (const key of ['q', 'repo', 'agent', 'origin', 'goal', 'kind', 'sort', 'dir'] as const) {
    const value = f[key]?.trim()
    if (value) params.set(key, value)
  }
  if (f.waiting) params.set('waiting', 'true')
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
