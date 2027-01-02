// The ticket list's address: filters, page and order, checked.

import { PAGE_SIZES, SORT_KEYS, stateNames, statesText, type TicketFilters } from './tickets'

export const GROUPS = ['open', 'active', 'review', 'blocked', 'done', 'cancelled'] as const
const ORIGINS = ['manual', 'milestone', 'autonomous'] as const
const GOALS = ['implement', 'analyze', 'review', 'backport'] as const
const DECISIONS = ['waiting', 'approved', 'changes_requested'] as const
const KINDS = ['discussion'] as const

export function pick<T extends string>(value: unknown, allowed: readonly T[]): T | undefined {
  return allowed.find((a) => a === value)
}

function text(value: unknown): string | undefined {
  return typeof value === 'string' && value ? value : undefined
}

/** A whole number of at least 1 from the address, as a number or a string. */
function count(value: unknown): number | undefined {
  const n = typeof value === 'number' ? value : typeof value === 'string' ? Number(value) : NaN
  return Number.isInteger(n) && n > 1 ? n : undefined
}

/** The waiting filter; the older address `waiting=true` opens as `you`. */
function waitingOn(search: Record<string, unknown>): TicketFilters['waiting_on'] {
  const side = pick(search.waiting_on, ['you', 'others'] as const)
  if (side) return side
  return search.waiting === true || search.waiting === 'true' ? 'you' : undefined
}

/** The ticket list's address: filters, page and order. */
export function ticketSearch(search: Record<string, unknown>): TicketFilters {
  const perPage = count(search.per_page)
  const state = statesText(stateNames(text(search.state)))
  return {
    q: text(search.q),
    // Exact states say more than a group: an address with both keeps the states.
    group: state ? undefined : pick(search.group, GROUPS),
    state,
    repo: text(search.repo),
    agent: text(search.agent),
    origin: pick(search.origin, ORIGINS),
    goal: pick(search.goal, GOALS),
    decision: pick(search.decision, DECISIONS),
    kind: pick(search.kind, KINDS),
    waiting_on: waitingOn(search),
    page: count(search.page),
    per_page: PAGE_SIZES.find((n) => n === perPage),
    sort: pick(search.sort, SORT_KEYS),
    dir: pick(search.dir, ['asc', 'desc'] as const),
  }
}

/** The address of `filters`, without the empty ones. */
export function searchOf(filters: TicketFilters): TicketFilters {
  return Object.fromEntries(Object.entries(filters).filter(([, v]) => v)) as TicketFilters
}
