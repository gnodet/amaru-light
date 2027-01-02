// What the page may offer for a ticket. Pure functions; the daemon refuses
// anything it does not allow (src/actions.rs), these only hide what it would.

import type {
  ErrorRest,
  Project,
  ProjectSettings,
  ReviewVerdict,
  SlotPlace,
  StateInfo,
  Ticket,
  TicketState,
  UsageLimit,
  WaitingOn,
} from './api/types'
import { plural, zonedTime } from './format'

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

/** What the reviewers decided, in words. */
export const DECISION: Record<ReviewVerdict, string> = {
  waiting: 'Waiting for review',
  approved: 'Approved',
  changes_requested: 'Changes requested',
}

/** What a usage limit means for the work on its account. */
export function limitText(
  l: Pick<UsageLimit, 'name' | 'resets_at' | 'until'>,
  zone: string,
  now: number = Date.now(),
): string {
  const at = zonedTime(l.until, zone, now)
  return l.resets_at
    ? `${l.name} hit its usage limit; work resumes at ${at}`
    : `${l.name} hit its usage limit and did not say until when; work is tried again at ${at}`
}

/** When a CLI's message says a limit resets: "resets Jan 2, 3pm (UTC)",
 *  "try again at Dec 20th, 2026 3:40 PM". */
const RESETS =
  /\b(resets|try again at)\s+(?:[^().\n]*?\s)?(?:\d{1,2}(?::\d{2})?\s*[ap]m|\d{1,2}:\d{2})\b(?:\s*\([\w/+-]+\))?/i

/** What the CLI said about a limit, with the time it resets in `zone`: the CLI
 *  writes it in the daemon's time zone. */
export function limitMessage(
  l: Pick<UsageLimit, 'message' | 'resets_at'>,
  zone: string,
  now: number = Date.now(),
): string {
  const { message, resets_at: at } = l
  return at ? message.replace(RESETS, (_, mark) => `${mark} ${zonedTime(at, zone, now)}`) : message
}

/** What a ticket that rests after an error says next to its state. */
export function restText(
  { errors, offline, until }: Pick<ErrorRest, 'errors' | 'offline' | 'until'>,
  zone: string,
  now: number = Date.now(),
): string {
  const why = offline ? 'for a connection' : `after ${plural(errors, 'error', 'errors')}`
  return `Waiting ${why}, next try at ${zonedTime(until, zone, now)}`
}

/** What a ticket whose review round waits for reviewers to finish commenting
 *  says next to its state. A review of someone's pull request waits for its
 *  author instead, to stop answering and pushing. */
export function reviewersText(
  t: Pick<Ticket, 'goal'> & { waits_for_reviewers: string },
  zone: string,
  now: number = Date.now(),
): string {
  const who =
    t.goal === 'review' ? 'the author to finish answering' : 'reviewers to finish commenting'
  return `Waiting for ${who}, until ${zonedTime(t.waits_for_reviewers, zone, now)}`
}

/** What a ticket that waits for a worker slot says next to its state. */
export function slotText({ position, waiting }: SlotPlace): string {
  return `Waiting for a slot (${position} of ${waiting})`
}

/** Whether the ticket's next step waits for a worker slot, for usage or for the
 *  next try after an error: its state is what it does next, not what it does now. */
export function isHeld(
  t: Pick<Ticket, 'waits_for_slot' | 'waits_for_limit' | 'waits_after_error'>,
): boolean {
  return t.waits_for_slot !== null || t.waits_for_limit !== null || t.waits_after_error !== null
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
    (t.goal === 'implement' || t.goal === 'backport') &&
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

/** What a ticket does when it is not the whole work on an issue. The reference of a
 *  backport says it already. */
export function goalNote(goal: Ticket['goal']): string {
  return goal === 'implement' || goal === 'backport' ? '' : goal
}

/** Unblocking does not answer a workflow approval or required form. */
export function canUnblock(t: Pick<Ticket, 'state' | 'answer_on_page' | 'data'>): boolean {
  return t.state === 'BLOCKED' && !t.answer_on_page && awaitedMode(t) === null
}

/** The pull request a blocked ticket waits for a person to choose babysit or
 *  takeover for: going on without a mode only asks again. */
export function awaitedMode(t: Pick<Ticket, 'state' | 'data'>): number | null {
  if (t.state !== 'BLOCKED' || t.data.goal !== 'implement') return null
  return t.data.awaiting_mode ?? null
}

/** The failed build a ticket works on; `issue` is null until one reports it. */
export function failedBuild(t: Pick<Ticket, 'data'>) {
  return t.data.goal === 'implement' ? t.data.build : undefined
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

/** What happens to a message sent to a discussion now, by its state. */
function discussionGuideHint(state: TicketState): string {
  switch (state) {
    case 'AWAITING_REVIEW':
      return 'The agent reads your message and replies.'
    case 'BLOCKED':
      return 'The discussion continues with your message.'
    case 'DONE':
    case 'CANCELLED':
      return 'Your message reopens the discussion, and the agent replies.'
    default:
      return 'A reply being written is stopped, and the agent goes on with your message.'
  }
}

/** What happens to guidance sent now, by the ticket's state. */
export function guideHint(
  t: Pick<Ticket, 'state' | 'goal' | 'kind' | 'pr_number' | 'answer_on_page' | 'data'>,
): string {
  if (t.goal === 'review') return reviewGuideHint(t.state)
  if (isDiscussion(t)) return discussionGuideHint(t.state)
  switch (t.state) {
    case 'BLOCKED':
      if (t.answer_on_page) return 'The ticket stays blocked and keeps your directions.'
      if (awaitedMode(t) !== null) return 'The ticket still waits for babysit or takeover.'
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

function reviewGuideHint(state: Ticket['state']): string {
  switch (state) {
    case 'AWAITING_REVIEW':
      return 'The reviewers read the pull request again with them, as the next round.'
    case 'DONE':
      return 'The review is over; ask for another one with Claim work.'
    case 'QUEUED':
    case 'WAITING':
    case 'PREPARING':
      return 'Every reviewer gets them with the pull request.'
    default:
      return 'Every reviewer reads the pull request again with them.'
  }
}

/**
 * When guidance sent now reaches an agent: at the daemon's next poll, or,
 * while the workflow waits for an answer on this page, after that answer.
 */
export function guideDelivery(t: Pick<Ticket, 'state' | 'answer_on_page' | 'data'>): string {
  if (t.state === 'BLOCKED' && t.answer_on_page)
    return 'The next agent step gets them once the workflow request is answered on this page.'
  if (awaitedMode(t) !== null) return 'The agent gets them once you choose babysit or takeover.'
  return 'The daemon picks them up at its next poll.'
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

/** The project settings of a ticket, when the daemon still lists it. */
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
  /** Exact states, as `statesText` writes them; takes the place of `group`. */
  state?: string
  repo?: string
  agent?: string
  origin?: Ticket['origin']
  goal?: Ticket['goal']
  /** Leave out the tickets with this goal, as the Tickets list leaves out reviews. */
  not_goal?: Ticket['goal']
  /** Only tickets whose open pull request has this review decision. */
  decision?: ReviewVerdict
  /** The ticket kind, used to pin the Discussions page to `discussion`. */
  kind?: Ticket['kind']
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

/** The state names in `text`: `CHECKING,QUEUED`. Names this page does not know stay. */
export function stateNames(text: string | undefined): string[] {
  return (text ?? '')
    .split(',')
    .map((name) => name.trim())
    .filter(Boolean)
}

/** State names as the address keeps them: each once and sorted, so that one selection has one address. */
export function statesText(names: readonly string[]): string | undefined {
  return [...new Set(names)].sort().join(',') || undefined
}

/** The filters the daemon gets: the Reviews tab asks for reviews, and the other
 * lists leave them out unless a goal is chosen. */
export function shownFilters(filters: TicketFilters, reviews: boolean): TicketFilters {
  if (reviews) return { ...filters, goal: 'review', not_goal: undefined }
  return filters.goal ? filters : { ...filters, not_goal: 'review' }
}

/** The query string of `GET /api/tickets` for one page of `f`. */
export function ticketParams(f: TicketFilters, states?: StateInfo[]): string {
  const params = new URLSearchParams({
    page: String(f.page ?? 1),
    per_page: String(f.per_page ?? DEFAULT_PAGE_SIZE),
  })
  const state = f.state ?? groupStates(f.group, states).join(',')
  if (state) params.set('state', state)
  for (const key of [
    'q',
    'repo',
    'agent',
    'origin',
    'goal',
    'not_goal',
    'kind',
    'decision',
    'sort',
    'dir',
  ] as const) {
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
