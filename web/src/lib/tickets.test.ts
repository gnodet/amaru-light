import { describe as group, expect, it } from 'vitest'
import type { StateInfo, Ticket } from './api/types'
import {
  badgeLabel,
  canPublish,
  canSetEffort,
  canSkipChecks,
  canUnblock,
  countsToGroups,
  groupOf,
  groupStates,
  guideDelivery,
  guideHint,
  isFinished,
  selfReviewLabel,
  stateLabel,
  ticketParams,
} from './tickets'
import { rangeText } from './pagination'
import { ticketSearch } from './ticket-search'

/** The query string `ticketParams` sends for `f`. */
const asked = (f: Parameters<typeof ticketParams>[0]) => new URLSearchParams(ticketParams(f))

function ticket(over: Partial<Ticket> = {}): Ticket {
  return {
    id: 1,
    repo: 'me/app',
    number: 4,
    kind: 'github',
    key: null,
    title: 'Fix the login',
    body: '',
    origin: 'manual',
    goal: 'implement',
    state: 'QUEUED',
    reason: null,
    branch: null,
    base: null,
    stacked_on: [],
    worktree: null,
    session_id: null,
    session_agent: null,
    pr_number: null,
    data: { goal: 'implement' },
    fix_rounds: 0,
    review_rounds: 0,
    blocked_at: null,
    blocked_from: null,
    summary: null,
    complete: false,
    self_reviewed: false,
    labels: [],
    guard_rejected: null,
    guard_allowed: [],
    review: null,
    checks_skipped_by: null,
    created_at: '2026-12-01T10:00:00Z',
    updated_at: '2026-12-01T10:00:00Z',
    reference: 'me/app#4',
    issue_url: 'https://github.com/me/app/issues/4',
    pr_url: null,
    branch_url: null,
    agent: 'claude',
    answer_on_page: false,
    fork_first: false,
    promote_refusal: null,
    fork_first_refusal: null,
    waiting_on: null,
    ...over,
  }
}

const states: StateInfo[] = [
  { name: 'QUEUED', active: true, terminal: false },
  { name: 'AWAITING_REVIEW', active: false, terminal: false },
  { name: 'BLOCKED', active: false, terminal: false },
  { name: 'DONE', active: false, terminal: true },
  { name: 'CANCELLED', active: false, terminal: true },
]

group('groupOf', () => {
  it('follows the daemon list', () => {
    expect(groupOf('QUEUED', states)).toBe('active')
    expect(groupOf('AWAITING_REVIEW', states)).toBe('review')
    expect(groupOf('BLOCKED', states)).toBe('blocked')
    expect(groupOf('DONE', states)).toBe('done')
    expect(groupOf('CANCELLED', states)).toBe('cancelled')
  })
  it('falls back before the daemon answered', () => {
    expect(groupOf('IMPLEMENTING')).toBe('active')
  })
  it('counts a ticket waiting for a dependency as in progress', () => {
    const waiting: StateInfo[] = [...states, { name: 'WAITING', active: false, terminal: false }]
    expect(groupOf('WAITING', waiting)).toBe('active')
    expect(groupOf('WAITING')).toBe('active')
    expect(groupStates('active', waiting)).toContain('WAITING')
    expect(groupStates('review', waiting)).not.toContain('WAITING')
  })
})

group('isFinished', () => {
  it('is true only for terminal states', () => {
    expect(isFinished('DONE', states)).toBe(true)
    expect(isFinished('CANCELLED')).toBe(true)
    expect(isFinished('IMPLEMENTING', states)).toBe(false)
    expect(isFinished('BLOCKED')).toBe(false)
  })
})

group('a ticket that waits for an answer on the page', () => {
  const waiting = { state: 'BLOCKED' as const, answer_on_page: true }
  it('offers neither Unblock nor Publish', () => {
    expect(canUnblock(ticket(waiting))).toBe(false)
    expect(canUnblock(ticket({ state: 'BLOCKED' }))).toBe(true)
    const publishable = { ...waiting, blocked_from: 'IMPLEMENTING' as const, branch: 'b' }
    expect(canPublish(ticket(publishable))).toBe(false)
  })
  it('says the guidance waits for the next agent step', () => {
    expect(guideHint(ticket(waiting))).toContain('stays blocked')
    expect(guideHint(ticket({ state: 'BLOCKED' }))).toContain('continues')
  })
  it('does not promise the next poll', () => {
    expect(guideDelivery(ticket(waiting))).toContain('answered on this page')
    expect(guideDelivery(ticket(waiting))).not.toContain('next poll')
    expect(guideHint(ticket(waiting))).not.toContain('next poll')
    expect(guideDelivery(ticket({ state: 'BLOCKED' }))).toContain('next poll')
    expect(guideDelivery(ticket({ state: 'AWAITING_REVIEW' }))).toContain('next poll')
  })
})

group('canPublish', () => {
  const blocked = { state: 'BLOCKED', blocked_from: 'CHECKING', branch: 'amaru/4' } as const
  it('needs committed work on a branch', () => {
    expect(canPublish(ticket(blocked))).toBe(true)
    expect(canPublish(ticket({ ...blocked, branch: null }))).toBe(false)
  })
  it('never publishes an analysis', () => {
    expect(canPublish(ticket({ ...blocked, goal: 'analyze' }))).toBe(false)
  })
  it('needs a blocked ticket stopped while working', () => {
    expect(canPublish(ticket({ ...blocked, blocked_from: 'PREPARING' }))).toBe(false)
    expect(canPublish(ticket({ ...blocked, state: 'CHECKING' }))).toBe(false)
  })
})

group('canSkipChecks', () => {
  it('allows checks ahead or failing ones', () => {
    expect(canSkipChecks(ticket({ state: 'IMPLEMENTING' }))).toBe(true)
    expect(canSkipChecks(ticket({ state: 'BLOCKED', blocked_from: 'CHECKING' }))).toBe(true)
    expect(canSkipChecks(ticket({ state: 'BLOCKED', blocked_from: 'PREPARING' }))).toBe(false)
    expect(canSkipChecks(ticket({ state: 'AWAITING_REVIEW' }))).toBe(false)
  })
})

group('ticket pages', () => {
  it('turns a group into the daemon states', () => {
    expect(groupStates('blocked', states)).toEqual(['BLOCKED'])
    expect(groupStates('done', states)).toEqual(['DONE'])
    expect(groupStates('cancelled', states)).toEqual(['CANCELLED'])
    expect(groupStates('open', states)).not.toContain('DONE')
    expect(groupStates(undefined, states)).toEqual([])
  })
  it('asks the daemon for one page with the filters', () => {
    const params = new URLSearchParams(
      ticketParams(
        { group: 'blocked', q: ' slow ', agent: 'other', page: 3, sort: 'title', dir: 'asc' },
        states,
      ),
    )
    expect(Object.fromEntries(params)).toEqual({
      page: '3',
      per_page: '25',
      state: 'BLOCKED',
      q: 'slow',
      agent: 'other',
      sort: 'title',
      dir: 'asc',
    })
  })
  it('counts the groups from the daemon counts', () => {
    expect(countsToGroups({ QUEUED: 2, BLOCKED: 1, DONE: 3, CANCELLED: 1 }, states)).toEqual({
      active: 2,
      review: 0,
      blocked: 1,
      done: 3,
      cancelled: 1,
    })
  })
  it('reads the address, dropping what it does not know', () => {
    expect(ticketSearch({ page: '2', per_page: 50, sort: 'nope', dir: 'asc', group: 'x' })).toEqual(
      expect.objectContaining({
        page: 2,
        per_page: 50,
        sort: undefined,
        dir: 'asc',
        group: undefined,
      }),
    )
    expect(ticketSearch({ page: 1, per_page: 7 })).toEqual(
      expect.objectContaining({ page: undefined, per_page: undefined }),
    )
  })
  it('keeps the waiting filter in the address and asks the daemon for it', () => {
    expect(ticketSearch({ waiting_on: 'you' }).waiting_on).toBe('you')
    expect(ticketSearch({ waiting_on: 'others' }).waiting_on).toBe('others')
    expect(ticketSearch({ waiting_on: 'team' }).waiting_on).toBeUndefined()
    expect(asked({ waiting_on: 'you' }).get('waiting_on')).toBe('you')
    expect(asked({ waiting_on: 'others' }).get('waiting_on')).toBe('others')
    expect(asked({}).has('waiting_on')).toBe(false)
    expect(asked({ waiting_on: 'you' }).has('waiting')).toBe(false)
  })
  it('opens the older waiting address as waiting for you', () => {
    expect(ticketSearch({ waiting: 'true' }).waiting_on).toBe('you')
    expect(ticketSearch({ waiting: true }).waiting_on).toBe('you')
    expect(ticketSearch({ waiting: 'yes' }).waiting_on).toBeUndefined()
    expect(ticketSearch({ waiting: 'true', waiting_on: 'others' }).waiting_on).toBe('others')
  })
  it('says a review in the fork on the state badge', () => {
    const awaiting = { state: 'AWAITING_REVIEW' as const, fork_first: true }
    const inFork = ticket({ ...awaiting, data: { goal: 'implement', promotion: { fork_pr: 7 } } })
    expect(badgeLabel(inFork)).toBe('review in fork')
    expect(badgeLabel(ticket({ ...awaiting, data: { goal: 'implement' } }))).toBe('review in fork')
    const promoted = ticket({
      ...awaiting,
      data: { goal: 'implement', promotion: { fork_pr: 7, upstream_pr: 30 } },
    })
    expect(badgeLabel(promoted)).toBe('awaiting review')
    expect(badgeLabel(ticket({ state: 'AWAITING_REVIEW', fork_first: false }))).toBe(
      'awaiting review',
    )
    expect(badgeLabel(ticket({ ...awaiting, state: 'ADDRESSING_REVIEW' }))).toBe(
      'addressing review',
    )
  })
  it('says which rows a page shows', () => {
    expect(rangeText(2, 25, 112)).toBe('Showing 26–50 of 112')
    expect(rangeText(5, 25, 112)).toBe('Showing 101–112 of 112')
    expect(rangeText(1, 25, 3)).toBe('3 tickets')
    expect(rangeText(1, 25, 1)).toBe('1 ticket')
  })
})

group('labels', () => {
  it('reads states and settings as words', () => {
    expect(stateLabel('SELF_REVIEW')).toBe('self review')
    expect(selfReviewLabel('same_agent')).toBe('same agent')
    expect(selfReviewLabel('on')).toContain('ticket')
    expect(selfReviewLabel('adaptive')).toContain('per change')
  })
})

group('effort', () => {
  it('lets a person set the effort only before implementation', () => {
    expect(canSetEffort('QUEUED')).toBe(true)
    expect(canSetEffort('PLANNING')).toBe(true)
    expect(canSetEffort('IMPLEMENTING')).toBe(false)
    expect(canSetEffort('DONE')).toBe(false)
  })
})
