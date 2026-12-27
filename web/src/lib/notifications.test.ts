import { describe, expect, it } from 'vitest'
import type { Notification, NotificationPage } from '@/lib/api/types'
import {
  badgeText,
  bellLabel,
  entityLabel,
  FILTERS,
  markRead,
  markReadUpTo,
  newAlerts,
  notificationTarget,
  type Known,
  type NotificationPages,
} from './notifications'

const note = (over: Partial<Notification> = {}): Notification => ({
  id: 1,
  subject: 'ticket:4:attention',
  source: 'event:1',
  kind: 'blocked',
  severity: 'action_required',
  title: 'acme/widgets#42 is blocked',
  description: null,
  ticket_id: null,
  run_id: null,
  step_id: null,
  cron_job_id: null,
  repo: null,
  count: 1,
  created_at: '2026-12-01T10:00:00Z',
  updated_at: '2026-12-01T10:00:00Z',
  read_at: null,
  resolved_at: null,
  ...over,
})

const known: Known = { projects: ['acme/widgets'], cronJobs: [3] }

describe('the bell', () => {
  it('shows no badge at zero, the count, and at most 99+', () => {
    expect(badgeText(0)).toBe('')
    expect(badgeText(1)).toBe('1')
    expect(badgeText(99)).toBe('99')
    expect(badgeText(100)).toBe('99+')
  })

  it('says the count in its name', () => {
    expect(bellLabel(0)).toBe('Notifications')
    expect(bellLabel(3)).toBe('Notifications, 3 unread')
    expect(bellLabel(250)).toBe('Notifications, 99+ unread')
  })
})

describe('where an item leads', () => {
  it('a ticket opens the ticket', () => {
    expect(notificationTarget(note({ ticket_id: 4, repo: 'acme/widgets' }), known)).toEqual({
      to: '/tickets/$id',
      params: { id: 4 },
    })
  })

  it('a run opens the run under its ticket', () => {
    const run = note({ ticket_id: 4, run_id: 7, repo: 'acme/widgets', kind: 'run_failed' })
    expect(notificationTarget(run, known)).toEqual({
      to: '/tickets/$id/runs/$runId',
      params: { id: 4, runId: 7 },
    })
  })

  it('a step or an intervention opens its run', () => {
    const step = note({
      ticket_id: 4,
      run_id: 7,
      step_id: 9,
      repo: 'ACME/Widgets',
      kind: 'approval',
    })
    expect(notificationTarget(step, known)).toEqual({
      to: '/tickets/$id/runs/$runId',
      params: { id: 4, runId: 7 },
    })
  })

  it('a run without a ticket opens it under its project', () => {
    const run = note({ run_id: 7, repo: 'acme/widgets' })
    expect(notificationTarget(run, known)).toEqual({
      to: '/projects/$owner/$name/runs/$runId',
      params: { owner: 'acme', name: 'widgets', runId: 7 },
    })
  })

  it('a cron job opens the job', () => {
    const job = note({ cron_job_id: 3, kind: 'cron_failed', severity: 'error' })
    expect(notificationTarget(job, known)).toEqual({ to: '/cron/$id', params: { id: 3 } })
  })

  it('a sign-in opens the accounts', () => {
    const signIn = note({ kind: 'sign_in', subject: 'agent:claude:sign_in', ticket_id: 4 })
    expect(notificationTarget(signIn, known)).toEqual({ to: '/agents/accounts' })
  })

  it('a project only opens the project', () => {
    expect(notificationTarget(note({ repo: 'acme/widgets' }), known)).toEqual({
      to: '/projects/$owner/$name',
      params: { owner: 'acme', name: 'widgets' },
    })
  })

  it('a run of a removed project opens its ticket', () => {
    const run = note({ ticket_id: 4, run_id: 7, repo: 'acme/old' })
    expect(notificationTarget(run, known)).toEqual({ to: '/tickets/$id', params: { id: 4 } })
  })

  it('a removed project without a ticket is not a link', () => {
    expect(notificationTarget(note({ repo: 'acme/old' }), known)).toBeNull()
  })

  it('a deleted cron job is not a link', () => {
    expect(notificationTarget(note({ cron_job_id: 8 }), known)).toBeNull()
  })

  it('a cron job is a link while the jobs are not loaded', () => {
    expect(notificationTarget(note({ cron_job_id: 8 }), { projects: [] })).toEqual({
      to: '/cron/$id',
      params: { id: 8 },
    })
  })

  it('names what it is about', () => {
    expect(entityLabel(note({ kind: 'sign_in', subject: 'agent:codex:sign_in' }))).toBe(
      'Agent codex',
    )
    expect(entityLabel(note({ repo: 'acme/widgets', ticket_id: 4 }))).toBe('acme/widgets')
    expect(entityLabel(note({ cron_job_id: 3 }))).toBe('Cron job 3')
    expect(entityLabel(note())).toBe('')
  })
})

describe('the filters', () => {
  it('are the API filters, in order', () => {
    expect(FILTERS.map((f) => f.value)).toEqual(['all', 'action_required', 'errors', 'activity'])
  })

  it('each have their own empty state', () => {
    const titles = FILTERS.map((f) => f.empty)
    const hints = FILTERS.map((f) => f.hint)
    expect(new Set(titles).size).toBe(FILTERS.length)
    expect(new Set(hints).size).toBe(FILTERS.length)
  })
})

const pages = (...lists: [Notification[], number][]): NotificationPages => ({
  pages: lists.map(([notifications, unread]): NotificationPage => ({
    notifications,
    unread,
    next_before: null,
  })),
  pageParams: lists.map(() => null),
})

describe('marking read', () => {
  it('marks one item and lowers the count in every page', () => {
    const data = pages([[note({ id: 3 }), note({ id: 2 })], 2], [[note({ id: 1 })], 2])
    const next = markRead(data, 2, 'now', 1)
    expect(next.pages.flatMap((p) => p.notifications).map((n) => n.read_at)).toEqual([
      null,
      'now',
      null,
    ])
    expect(next.pages.map((p) => p.unread)).toEqual([1, 1])
  })

  it('leaves an item already read as it was', () => {
    const data = pages([[note({ id: 2, read_at: 'before' })], 0])
    expect(markRead(data, 2, 'now', 0).pages[0]?.notifications[0]?.read_at).toBe('before')
  })

  it('marks all up to the newest seen, and leaves later ones unread', () => {
    const data = pages([[note({ id: 5 }), note({ id: 4 }), note({ id: 3 })], 3])
    const next = markReadUpTo(data, 4, 'now', 1)
    expect(next.pages[0]?.notifications.map((n) => n.read_at)).toEqual([null, 'now', 'now'])
    expect(next.pages[0]?.unread).toBe(1)
  })
})

describe('what screen readers hear', () => {
  it('announces a new action-required item once', () => {
    const first = newAlerts(undefined, [note({ id: 1 })])
    expect(first.fresh).toEqual([])
    const second = newAlerts(first.seen, [note({ id: 2 }), note({ id: 1 })])
    expect(second.fresh.map((n) => n.id)).toEqual([2])
    expect(newAlerts(second.seen, [note({ id: 2 }), note({ id: 1 })]).fresh).toEqual([])
  })

  it('never announces what was there at the first load, a resolved alert or an error', () => {
    const start = newAlerts(undefined, [note({ id: 1 }), note({ id: 2 })])
    const later = newAlerts(start.seen, [
      note({ id: 3, resolved_at: '2026-12-01T11:00:00Z' }),
      note({ id: 4, severity: 'error', kind: 'failed' }),
      note({ id: 5, severity: 'success', kind: 'finished' }),
      note({ id: 2 }),
    ])
    expect(later.fresh).toEqual([])
  })

  it('announces an alert rewritten under a seen id, once', () => {
    const failed = note({ id: 1, severity: 'error', kind: 'failed' })
    const start = newAlerts(undefined, [failed])
    // The daemon rewrites the subject's open alert in place: same id, newer time.
    const approval = note({ id: 1, kind: 'approval', updated_at: '2026-12-01T11:00:00Z' })
    const rewritten = newAlerts(start.seen, [approval])
    expect(rewritten.fresh.map((n) => n.id)).toEqual([1])
    expect(newAlerts(rewritten.seen, [approval]).fresh).toEqual([])
    // Read, then blocked again for another reason: unread anew.
    const read = newAlerts(rewritten.seen, [{ ...approval, read_at: '2026-12-01T11:01:00Z' }])
    const again = note({ id: 1, kind: 'blocked', updated_at: '2026-12-01T11:05:00Z' })
    expect(newAlerts(read.seen, [again]).fresh.map((n) => n.id)).toEqual([1])
  })
})
