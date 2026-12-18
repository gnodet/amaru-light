import { describe as group, expect, it } from 'vitest'
import type { StateInfo, Ticket } from './api/types'
import {
  canPublish,
  canUnblock,
  canResolve,
  canRetry,
  guideDelivery,
  canSkipChecks,
  countsToGroups,
  groupOf,
  groupStates,
  guideHint,
  isDiscussion,
  selfReviewLabel,
  stateLabel,
  ticketParams,
} from './tickets'
import { rangeText } from './pagination'
import { ticketSearch } from './ticket-search'

function ticket(over: Partial<Ticket> = {}): Ticket {
  return {
    id: 1,
    repo: 'me/app',
    number: 4,
    key: null,
    title: 'Fix the login',
    body: '',
    origin: 'manual',
    goal: 'implement',
    kind: 'github',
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

group('discussions', () => {
  it('resolves only an open discussion', () => {
    expect(canResolve(ticket({ kind: 'discussion', state: 'AWAITING_REVIEW' }))).toBe(true)
    expect(canResolve(ticket({ kind: 'discussion', state: 'DONE' }))).toBe(false)
    expect(canResolve(ticket({ kind: 'github', state: 'AWAITING_REVIEW' }))).toBe(false)
    expect(isDiscussion(ticket({ kind: 'discussion' }))).toBe(true)
  })
  it('never offers to skip or publish a discussion', () => {
    const d = ticket({ kind: 'discussion', state: 'IMPLEMENTING' })
    expect(canSkipChecks(d)).toBe(false)
    expect(
      canPublish(
        ticket({
          kind: 'discussion',
          state: 'BLOCKED',
          blocked_from: 'CHECKING',
          branch: 'amaru/discuss-1',
        }),
      ),
    ).toBe(false)
  })
  it('hints at a conversation, not checks', () => {
    expect(guideHint(ticket({ kind: 'discussion', state: 'AWAITING_REVIEW' }))).toMatch(
      /reads your message/,
    )
    expect(guideHint(ticket({ kind: 'discussion', state: 'IMPLEMENTING' }))).toMatch(/replies when/)
    // A discussion never waits for a workflow request on the page.
    const blocked = ticket({ kind: 'discussion', state: 'BLOCKED', answer_on_page: true })
    expect(guideHint(blocked)).toMatch(/replies when/)
  })
  it('reopens a discussion by message, never by retry', () => {
    expect(canRetry(ticket({ kind: 'discussion', state: 'CANCELLED' }))).toBe(false)
    expect(canRetry(ticket({ kind: 'github', state: 'CANCELLED' }))).toBe(true)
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
    expect(ticketSearch({ waiting: 'true' }).waiting).toBe(true)
    expect(ticketSearch({ waiting: true }).waiting).toBe(true)
    expect(ticketSearch({ waiting: 'yes' }).waiting).toBeUndefined()
    expect(new URLSearchParams(ticketParams({ waiting: true })).get('waiting')).toBe('true')
    expect(new URLSearchParams(ticketParams({})).has('waiting')).toBe(false)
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
  })
})
