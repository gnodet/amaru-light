import { describe as group, expect, it } from 'vitest'
import type { Ticket } from './api/types'
import { forkFlow, isPromoted, offersForkFirst, offersPromote, workFork } from './promotion'

function ticket(over: Partial<Ticket> = {}): Ticket {
  return {
    id: 1,
    repo: 'me/app',
    number: 4,
    kind: 'github',
    key: null,
    title: 'Fix the login',
    body: '',
    origin: 'autonomous',
    goal: 'implement',
    state: 'AWAITING_REVIEW',
    reason: null,
    branch: 'amaru/4',
    base: 'main',
    push_to: 'bot/app',
    stacked_on: [],
    worktree: null,
    session_id: null,
    session_agent: null,
    pr_number: 12,
    data: { goal: 'implement', fork_first: true },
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
    pr_url: 'https://github.com/bot/app/pull/12',
    branch_url: null,
    agent: null,
    answer_on_page: false,
    waits_for_limit: null,
    waits_after_error: null,
    waits_for_reviewers: null,
    waits_for_slot: null,
    review_decision: null,
    fork_first: true,
    promote_refusal: null,
    fork_first_refusal: null,
    waiting_on: null,
    ...over,
  }
}

const labels = (t: Ticket) => forkFlow(t)?.map((i) => [i.name, i.label ?? i.pending])

group('forkFlow', () => {
  it('is null for a ticket that works upstream', () => {
    expect(forkFlow(ticket({ fork_first: false, data: { goal: 'implement' } }))).toBeNull()
    expect(forkFlow(ticket({ data: { goal: 'analyze' } }))).toBeNull()
  })

  it('names the fork pull request and the upstream issue before promotion', () => {
    expect(labels(ticket())).toEqual([
      ['Fork pull request', 'bot/app#12'],
      ['Upstream issue', 'me/app#4'],
      ['Upstream pull request', 'Opens on promotion, once you approve its text'],
    ])
    expect(forkFlow(ticket())?.[0]?.url).toBe('https://github.com/bot/app/pull/12')
  })

  it('waits for the first push before the fork pull request', () => {
    const flow = forkFlow(ticket({ pr_number: null, state: 'QUEUED' }))
    expect(flow?.[0]).toMatchObject({ label: null, url: null })
    expect(flow?.[0]?.pending).toMatch(/first pushed/)
  })

  it('reads the promotion once the upstream pull request is open', () => {
    const t = ticket({
      // At promotion the ticket's pull request becomes the upstream one.
      pr_number: 30,
      data: {
        goal: 'implement',
        fork_first: true,
        promotion: { fork_pr: 12, upstream_pr: 30, fork_pr_closed: true },
      },
    })
    expect(isPromoted(t)).toBe(true)
    expect(labels(t)).toEqual([
      ['Fork pull request', 'bot/app#12'],
      ['Upstream issue', 'me/app#4'],
      ['Upstream pull request', 'me/app#30'],
    ])
    expect(forkFlow(t)?.[2]?.url).toBe('https://github.com/me/app/pull/30')
  })

  it('links on the GitHub instance the daemon uses', () => {
    const flow = forkFlow(ticket(), 'https://ghe.example.org')
    expect(flow?.[0]?.url).toBe('https://ghe.example.org/bot/app/pull/12')
    expect(flow?.[1]?.url).toBe('https://ghe.example.org/me/app/issues/4')
  })

  it('starts from the fork issue of a fork ticket, whose upstream issue promotion creates', () => {
    const t = ticket({
      kind: 'fork:bot/app',
      push_to: 'bot/app',
      issue_url: 'https://github.com/bot/app/issues/4',
    })
    expect(workFork(t)).toBe('bot/app')
    expect(labels(t)).toEqual([
      ['Fork issue', 'bot/app#4'],
      ['Fork pull request', 'bot/app#12'],
      ['Upstream issue', 'Created on promotion, once you approve its text'],
      ['Upstream pull request', 'Opens on promotion, once you approve its text'],
    ])
    const created = ticket({
      kind: 'fork:bot/app',
      data: {
        goal: 'implement',
        promotion: { fork_pr: 12, upstream_issue: 7 },
      },
    })
    expect(forkFlow(created)?.[2]).toMatchObject({
      label: 'me/app#7',
      url: 'https://github.com/me/app/issues/7',
    })
  })
})

group('offersPromote', () => {
  it('offers it on open fork-first work not promoted yet', () => {
    expect(offersPromote(ticket())).toBe(true)
    // A running review round still shows it, disabled with the daemon's reason.
    expect(offersPromote(ticket({ state: 'ADDRESSING_REVIEW' }))).toBe(true)
  })

  it('does not offer it upstream, once promoted, or once ended', () => {
    expect(offersPromote(ticket({ fork_first: false }))).toBe(false)
    expect(offersPromote(ticket({ state: 'DONE' }))).toBe(false)
    const promoted = ticket({
      data: { goal: 'implement', promotion: { fork_pr: 12, upstream_pr: 30 } },
    })
    expect(offersPromote(promoted)).toBe(false)
  })
})

group('offersForkFirst', () => {
  const upstream = ticket({ fork_first: false, state: 'QUEUED', push_to: null, pr_number: null })

  it('offers the switch on GitHub issues of a project with a fork', () => {
    expect(offersForkFirst(upstream, { fork: 'bot/app' })).toBe(true)
    expect(offersForkFirst(upstream, { fork: null })).toBe(false)
    expect(offersForkFirst(upstream, undefined)).toBe(false)
  })

  it('keeps it for a fork-first ticket whose project lost its fork, so it can be turned off', () => {
    expect(offersForkFirst(ticket({ state: 'QUEUED' }), { fork: null })).toBe(true)
  })

  it('shows it on a fork issue, where the daemon keeps it on', () => {
    expect(offersForkFirst(ticket({ kind: 'fork:bot/app' }), { fork: 'bot/app' })).toBe(true)
  })

  it('does not offer it where it cannot apply', () => {
    const fork = { fork: 'bot/app' }
    expect(offersForkFirst({ ...upstream, kind: 'jira' }, fork)).toBe(false)
    expect(offersForkFirst({ ...upstream, kind: 'external:org/lib' }, fork)).toBe(false)
    expect(offersForkFirst({ ...upstream, origin: 'adopted' }, fork)).toBe(false)
    expect(offersForkFirst({ ...upstream, state: 'CANCELLED' }, fork)).toBe(false)
    expect(offersForkFirst({ ...upstream, data: { goal: 'analyze' } }, fork)).toBe(false)
  })
})
