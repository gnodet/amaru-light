// What the notification center shows and where its items lead: pure, so that
// the tests can check it without a page.

import type { InfiniteData } from '@tanstack/react-query'
import { CircleCheck, CircleX, Info, TriangleAlert, type LucideIcon } from 'lucide-react'
import type { Notification, NotificationFilter, NotificationPage } from '@/lib/api/types'

/** The cache of one list: its pages, newest first. */
export type NotificationPages = InfiniteData<NotificationPage, number | null>

/** The bell's badge: nothing at zero, and at most `99+`. */
export function badgeText(unread: number): string {
  if (unread <= 0) return ''
  return unread > 99 ? '99+' : String(unread)
}

/** The bell's accessible name, which carries the count. */
export function bellLabel(unread: number): string {
  return unread > 0 ? `Notifications, ${badgeText(unread)} unread` : 'Notifications'
}

/** How each severity looks, with words for those who do not see the colour. */
export const SEVERITY: Record<
  Notification['severity'],
  { icon: LucideIcon; tone: string; label: string }
> = {
  action_required: { icon: TriangleAlert, tone: 'text-warning', label: 'Action required' },
  error: { icon: CircleX, tone: 'text-destructive', label: 'Error' },
  success: { icon: CircleCheck, tone: 'text-success', label: 'Success' },
  info: { icon: Info, tone: 'text-info', label: 'Information' },
}

/** The panel's filters, in order, with what each says when it has nothing. */
export const FILTERS: { value: NotificationFilter; label: string; empty: string; hint: string }[] =
  [
    {
      value: 'all',
      label: 'All',
      empty: 'No notifications',
      hint: 'What needs you, what failed and what finished shows here.',
    },
    {
      value: 'action_required',
      label: 'Action required',
      empty: 'Nothing waits for you',
      hint: 'Approvals, reviews, questions and sign-ins that wait for a person show here.',
    },
    {
      value: 'errors',
      label: 'Errors',
      empty: 'No errors',
      hint: 'Failed tickets, runs and cron jobs show here.',
    },
    {
      value: 'activity',
      label: 'Activity',
      empty: 'No activity yet',
      hint: 'Finished tickets and other news show here.',
    },
  ]

/** Where an item leads, as the router's `to` and `params`. */
export type NotificationTarget =
  | { to: '/agents/accounts' }
  | { to: '/cron/$id'; params: { id: number } }
  | { to: '/tickets/$id/runs/$runId'; params: { id: number; runId: number } }
  | {
      to: '/projects/$owner/$name/runs/$runId'
      params: { owner: string; name: string; runId: number }
    }
  | { to: '/tickets/$id'; params: { id: number } }
  | { to: '/projects/$owner/$name'; params: { owner: string; name: string } }

/** What the page knows exists, to send no one to a removed entity. */
export interface Known {
  /** The daemon's projects, `owner/name`. */
  projects: readonly string[]
  /** The cron jobs' ids; undefined while not loaded, when any job is taken to exist. */
  cronJobs?: readonly number[]
}

/** The project a repository is, if it still is one. */
function project(repo: string | null, known: Known) {
  if (!repo) return null
  const found = known.projects.find((p) => p.toLowerCase() === repo.toLowerCase())
  const [owner, name] = found?.split('/') ?? []
  return owner && name ? { owner, name } : null
}

/** Where clicking `n` leads, or null when nothing it is about exists any more. */
export function notificationTarget(n: Notification, known: Known): NotificationTarget | null {
  const ticket =
    n.ticket_id === null ? null : ({ to: '/tickets/$id', params: { id: n.ticket_id } } as const)
  if (n.kind === 'sign_in') return { to: '/agents/accounts' }
  if (n.cron_job_id !== null) {
    if (!known.cronJobs || known.cronJobs.includes(n.cron_job_id))
      return { to: '/cron/$id', params: { id: n.cron_job_id } }
    return ticket
  }
  const repo = project(n.repo, known)
  if (n.run_id !== null && repo) {
    // A run lives under its ticket; the project's address only sends there.
    if (n.ticket_id !== null)
      return { to: '/tickets/$id/runs/$runId', params: { id: n.ticket_id, runId: n.run_id } }
    return { to: '/projects/$owner/$name/runs/$runId', params: { ...repo, runId: n.run_id } }
  }
  if (ticket) return ticket
  if (repo) return { to: '/projects/$owner/$name', params: repo }
  return null
}

/** The agent a sign-in notification is about (`notify::signs_in`). */
function agentOf(subject: string): string | null {
  const match = /^agent:(.+):sign_in$/.exec(subject)
  return match?.[1] ?? null
}

/** What an item is about, in a few words: the repository, the job or the agent. */
export function entityLabel(n: Notification): string {
  if (n.kind === 'sign_in') {
    const agent = agentOf(n.subject)
    if (agent) return `Agent ${agent}`
  }
  if (n.repo) return n.repo
  if (n.cron_job_id !== null) return `Cron job ${n.cron_job_id}`
  return ''
}

/** Whether an item still waits for a person. */
export function needsAction(n: Notification): boolean {
  return n.severity === 'action_required' && n.resolved_at === null
}

/** `data` with `id` read at `at`; `drop` is how much `unread` goes down. */
export function markRead(
  data: NotificationPages,
  id: number,
  at: string,
  drop: number,
): NotificationPages {
  return {
    ...data,
    pages: data.pages.map((page) => ({
      ...page,
      unread: Math.max(0, page.unread - drop),
      notifications: page.notifications.map((n) =>
        n.id === id && n.read_at === null ? { ...n, read_at: at } : n,
      ),
    })),
  }
}

/** `data` with every item up to `upTo` read at `at`, and `unread` left. */
export function markReadUpTo(
  data: NotificationPages,
  upTo: number,
  at: string,
  unread: number,
): NotificationPages {
  return {
    ...data,
    pages: data.pages.map((page) => ({
      ...page,
      unread,
      notifications: page.notifications.map((n) =>
        n.id <= upTo && n.read_at === null ? { ...n, read_at: at } : n,
      ),
    })),
  }
}

/** What makes an item that waits new to announce: the daemon rewrites an open
 *  alert under its id, so the time it was rewritten is part of it. */
const alertKey = (n: Notification) => `${n.id}@${n.updated_at}`

/**
 * The action-required items to announce once: those that wait for a person,
 * unread and unresolved, and were not `seen` so before, including an alert
 * rewritten under an id that was seen. On the first load (`seen` undefined)
 * every item is taken as seen.
 */
export function newAlerts(
  seen: ReadonlySet<string> | undefined,
  items: readonly Notification[],
): { seen: Set<string>; fresh: Notification[] } {
  const next = new Set(seen)
  const fresh: Notification[] = []
  for (const n of items) {
    if (!needsAction(n) || n.read_at !== null) continue
    const key = alertKey(n)
    if (next.has(key)) continue
    next.add(key)
    if (seen) fresh.push(n)
  }
  return { seen: next, fresh }
}
