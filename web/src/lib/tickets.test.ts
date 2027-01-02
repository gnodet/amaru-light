import { describe as group, expect, it } from 'vitest'
import type { StateInfo, Ticket } from './api/types'
import {
  shownFilters,
  awaitedMode,
  badgeLabel,
  failedBuild,
  canPublish,
  canSetEffort,
  canUnblock,
  canResolve,
  canRetry,
  guideDelivery,
  guideHint,
  isHeld,
  limitMessage,
  limitText,
  restText,
  reviewersText,
  canSkipChecks,
  countsToGroups,
  groupOf,
  groupStates,
  isDiscussion,
  isFinished,
  slotText,
  stateLabel,
  stateNames,
  statesText,
  ticketParams,
} from './tickets'
import { rangeText } from './pagination'
import { searchOf, ticketSearch } from './ticket-search'

/** The query string `ticketParams` sends for `f`. */
const asked = (f: Parameters<typeof ticketParams>[0]) => new URLSearchParams(ticketParams(f))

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
    waits_for_limit: null,
    waits_after_error: null,
    waits_for_reviewers: null,
    waits_for_slot: null,
    review_decision: null,
    fork_first: false,
    promote_refusal: null,
    fork_first_refusal: null,
    waiting_on: null,
    ...over,
  }
}

it('says when the work of a limited account goes on', () => {
  const zone = 'America/Sao_Paulo'
  const now = Date.parse('2026-12-15T17:34:00Z')
  const limit = { name: 'Work', resets_at: '2026-12-15T20:40:00Z', until: '2026-12-15T20:40:00Z' }
  expect(limitText(limit, zone, now)).toBe(
    'Work hit its usage limit; work resumes at 17:40 (America/Sao_Paulo)',
  )
  expect(limitText({ ...limit, resets_at: null }, zone, now)).toBe(
    'Work hit its usage limit and did not say until when; work is tried again at 17:40 (America/Sao_Paulo)',
  )
})

it('says what the CLI said of a limit, with its reset in the time zone', () => {
  const now = Date.parse('2026-12-15T17:34:00Z')
  const said = (message: string, resets_at: string | null = '2026-12-15T20:40:00Z') =>
    limitMessage({ message, resets_at }, 'America/Sao_Paulo', now)
  const at = '17:40 (America/Sao_Paulo)'
  for (const time of ['8:40pm (UTC)', '20:40 (UTC)', 'Dec 15, 8:40pm (UTC)', 'Dec 15 at 8:40pm'])
    expect(said(`You've hit your 5-hour limit · resets ${time}`)).toBe(
      `You've hit your 5-hour limit · resets ${at}`,
    )
  expect(said('Upgrade to Pro or try again at Dec 15th, 2026 8:40 PM.')).toBe(
    `Upgrade to Pro or try again at ${at}.`,
  )
  // Nothing to replace, or nothing known to replace it with.
  expect(said('Usage limit reached. Try again in 3 hours.')).toBe(
    'Usage limit reached. Try again in 3 hours.',
  )
  expect(said('Limit · resets 25:99 (UTC)', null)).toBe('Limit · resets 25:99 (UTC)')
})

it('says when a ticket is tried again after errors', () => {
  const zone = 'America/Sao_Paulo'
  const now = Date.parse('2026-12-15T17:34:00Z')
  const rest = { errors: 4, offline: false, until: '2026-12-15T18:34:00Z' }
  expect(restText(rest, zone, now)).toBe(
    'Waiting after 4 errors, next try at 15:34 (America/Sao_Paulo)',
  )
  expect(restText({ ...rest, errors: 1 }, zone, now)).toBe(
    'Waiting after 1 error, next try at 15:34 (America/Sao_Paulo)',
  )
  expect(restText({ ...rest, errors: 0, offline: true }, zone, now)).toBe(
    'Waiting for a connection, next try at 15:34 (America/Sao_Paulo)',
  )
})

it('says until when a review round waits for reviewers', () => {
  const zone = 'America/Sao_Paulo'
  const now = Date.parse('2026-12-15T17:34:00Z')
  const waits = { goal: 'implement' as const, waits_for_reviewers: '2026-12-15T17:44:00Z' }
  expect(reviewersText(waits, zone, now)).toBe(
    'Waiting for reviewers to finish commenting, until 14:44 (America/Sao_Paulo)',
  )
  expect(reviewersText({ ...waits, goal: 'review' }, zone, now)).toBe(
    'Waiting for the author to finish answering, until 14:44 (America/Sao_Paulo)',
  )
})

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
    // A review pushes nothing, and its pull request is still open at the end.
    const review = { goal: 'review', pr_number: 5 } as const
    expect(guideHint(ticket({ ...review, state: 'DONE' }))).not.toContain('merged')
    expect(guideHint(ticket({ ...review, state: 'AWAITING_REVIEW' }))).not.toContain('pushed')
  })
  it('does not promise the next poll', () => {
    expect(guideDelivery(ticket(waiting))).toContain('answered on this page')
    expect(guideDelivery(ticket(waiting))).not.toContain('next poll')
    expect(guideHint(ticket(waiting))).not.toContain('next poll')
    expect(guideDelivery(ticket({ state: 'BLOCKED' }))).toContain('next poll')
    expect(guideDelivery(ticket({ state: 'AWAITING_REVIEW' }))).toContain('next poll')
  })
})

group('awaitedMode', () => {
  const data = { goal: 'implement', awaiting_mode: 50 } as const
  it('takes the place of Unblock while the ticket is blocked', () => {
    expect(awaitedMode(ticket({ state: 'BLOCKED', data }))).toBe(50)
    expect(canUnblock(ticket({ state: 'BLOCKED', data }))).toBe(false)
    expect(guideHint(ticket({ state: 'BLOCKED', data }))).toContain('babysit or takeover')
    expect(guideDelivery(ticket({ state: 'BLOCKED', data }))).toContain('babysit or takeover')
    expect(awaitedMode(ticket({ state: 'QUEUED', data }))).toBeNull()
    expect(awaitedMode(ticket({ state: 'BLOCKED' }))).toBeNull()
    expect(awaitedMode(ticket({ state: 'BLOCKED', data: { goal: 'review' } }))).toBeNull()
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
    expect(canPublish(ticket({ ...blocked, goal: 'review' }))).toBe(false)
    expect(canPublish(ticket({ ...blocked, goal: 'backport' }))).toBe(true)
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
    // A message stops the reply being written; the agent goes on with it.
    expect(guideHint(ticket({ kind: 'discussion', state: 'IMPLEMENTING' }))).toMatch(
      /stopped, and the agent goes on/,
    )
    // A discussion never waits for a workflow request on the page.
    const blocked = ticket({ kind: 'discussion', state: 'BLOCKED', answer_on_page: true })
    expect(guideHint(blocked)).toMatch(/continues with your message/)
    for (const state of ['DONE', 'CANCELLED'] as const) {
      expect(guideHint(ticket({ kind: 'discussion', state }))).toMatch(/reopens the discussion/)
    }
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
  it('writes one address for one selection of states', () => {
    expect(statesText(['QUEUED', 'CHECKING', 'QUEUED'])).toBe('CHECKING,QUEUED')
    expect(statesText([])).toBeUndefined()
    expect(stateNames('CHECKING,QUEUED')).toEqual(['CHECKING', 'QUEUED'])
    expect(stateNames(undefined)).toEqual([])
    expect(ticketSearch({ state: ' QUEUED,,CHECKING,QUEUED' }).state).toBe('CHECKING,QUEUED')
    for (const state of ['', ',', 7, null]) expect(ticketSearch({ state }).state).toBeUndefined()
    const search = searchOf(ticketSearch({ state: 'QUEUED,CHECKING' }))
    expect(search).toEqual({ state: 'CHECKING,QUEUED' })
    expect(searchOf(ticketSearch({ ...search }))).toEqual(search)
  })
  it('keeps the exact states of an address that also names a group', () => {
    const both = ticketSearch({ state: 'BLOCKED', group: 'done' })
    expect(both).toMatchObject({ state: 'BLOCKED', group: undefined })
    expect(ticketSearch({ state: ',', group: 'done' }).group).toBe('done')
  })
  it('asks for exactly the chosen states, with every other filter', () => {
    const others = {
      q: 'slow',
      repo: 'me/app',
      agent: 'claude',
      origin: 'manual',
      goal: 'implement',
      decision: 'approved',
      sort: 'title',
      dir: 'asc',
    } as const
    const params = ticketParams(
      { ...others, state: 'CHECKING,QUEUED', waiting_on: 'you', page: 2, per_page: 50 },
      states,
    )
    expect(Object.fromEntries(new URLSearchParams(params))).toEqual({
      ...others,
      state: 'CHECKING,QUEUED',
      waiting_on: 'you',
      page: '2',
      per_page: '50',
    })
  })
  it('passes on a state it does not know as it is', () => {
    const { state } = ticketSearch({ state: 'REHEARSING' })
    expect(new URLSearchParams(ticketParams({ state }, states)).get('state')).toBe('REHEARSING')
    expect(new URLSearchParams(ticketParams({ state })).get('state')).toBe('REHEARSING')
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
  it('keeps the review decision in the address and asks the daemon for it', () => {
    expect(ticketSearch({ decision: 'approved' }).decision).toBe('approved')
    expect(ticketSearch({ decision: 'nope' }).decision).toBeUndefined()
    const params = new URLSearchParams(ticketParams({ decision: 'changes_requested' }))
    expect(params.get('decision')).toBe('changes_requested')
  })
  it('says which rows a page shows', () => {
    expect(rangeText(2, 25, 112)).toBe('Showing 26–50 of 112')
    expect(rangeText(5, 25, 112)).toBe('Showing 101–112 of 112')
    expect(rangeText(1, 25, 3)).toBe('3 tickets')
    expect(rangeText(1, 25, 1)).toBe('1 ticket')
  })
})

group('labels', () => {
  it('reads states as words', () => {
    expect(stateLabel('SELF_REVIEW')).toBe('self review')
  })
})

it('says where a ticket stands in the queue for a slot', () => {
  expect(slotText({ position: 2, waiting: 5 })).toBe('Waiting for a slot (2 of 5)')
})

it('tells a ticket that waits for its turn from one at work', () => {
  expect(isHeld(ticket({ state: 'PREPARING' }))).toBe(false)
  expect(isHeld(ticket({ waits_for_slot: { position: 1, waiting: 1 } }))).toBe(true)
  const rest = {
    errors: 1,
    error: 'API overloaded',
    offline: false,
    until: '2026-12-15T18:34:00Z',
    hears_reviewers: true,
  }
  expect(isHeld(ticket({ waits_after_error: rest }))).toBe(true)
})

it('names the failed build only of a ticket about one', () => {
  const build = { name: 'Nightly', issue: null }
  expect(failedBuild({ data: { goal: 'implement', build } })).toBe(build)
  expect(failedBuild({ data: { goal: 'implement' } })).toBeUndefined()
  expect(failedBuild({ data: { goal: 'analyze' } })).toBeUndefined()
})

group('effort', () => {
  it('lets a person set the effort only before implementation', () => {
    expect(canSetEffort('QUEUED')).toBe(true)
    expect(canSetEffort('PLANNING')).toBe(true)
    expect(canSetEffort('IMPLEMENTING')).toBe(false)
    expect(canSetEffort('DONE')).toBe(false)
  })
})

group('shownFilters', () => {
  it('leaves reviews out of the Tickets list unless a goal is chosen', () => {
    expect(shownFilters({}, false)).toEqual({ not_goal: 'review' })
    expect(shownFilters({ goal: 'review' }, false)).toEqual({ goal: 'review' })
    expect(shownFilters({ q: 'x' }, true)).toEqual({ q: 'x', goal: 'review', not_goal: undefined })
    expect(ticketParams(shownFilters({}, false))).toContain('not_goal=review')
  })
})
