// What the ticket page shows of fork-first work and its promotion upstream.
// Pure functions over the ticket the daemon sends (src/web/api.rs); the
// daemon refuses what it does not allow (src/actions.rs).

import type { ImplementationData, ProjectSettings, Ticket } from './api/types'
import { isOpen } from './tickets'

/** One place of the fork → upstream path: a link once it exists, else what makes it. */
export interface FlowItem {
  name: string
  /** `owner/name#42` once it exists. */
  label: string | null
  url: string | null
  /** Why it does not exist yet, when it does not. */
  pending: string | null
}

type FlowTicket = Pick<
  Ticket,
  'repo' | 'number' | 'kind' | 'push_to' | 'pr_number' | 'data' | 'fork_first' | 'issue_url'
>

const impl = (t: Pick<Ticket, 'data'>): ImplementationData | null =>
  t.data.goal === 'implement' ? t.data : null

/** The fork a fork issue belongs to, from its kind `fork:owner/name`. */
function forkOfKind(kind: string): string | null {
  return kind.startsWith('fork:') ? kind.slice('fork:'.length) : null
}

/** The fork the ticket works in: a fork issue's repository, else the pinned one. */
export function workFork(t: Pick<Ticket, 'kind' | 'push_to'>): string | null {
  return forkOfKind(t.kind) ?? t.push_to ?? null
}

/** Whether the upstream pull request is open, which ends the work on the fork. */
export function isPromoted(t: Pick<Ticket, 'data'>): boolean {
  return impl(t)?.promotion?.upstream_pr != null
}

const item = (
  web: string,
  name: string,
  repo: string | null,
  path: 'issues' | 'pull',
  number: number | null | undefined,
  pending: string,
): FlowItem =>
  repo && number != null
    ? {
        name,
        label: `${repo}#${number}`,
        url: `${web}/${repo}/${path}/${number}`,
        pending: null,
      }
    : { name, label: null, url: null, pending }

/**
 * The fork issue (for a ticket from one), the fork pull request, the upstream
 * issue and the upstream pull request of a fork-first ticket, linked on `web`
 * (`githubUrl` of the daemon's GitHub host); null for a ticket that works
 * upstream.
 */
export function forkFlow(t: FlowTicket, web = 'https://github.com'): FlowItem[] | null {
  if (!t.fork_first || !impl(t)) return null
  const fork = workFork(t)
  const promotion = impl(t)?.promotion
  const promoted = isPromoted(t)
  const ownFork = forkOfKind(t.kind)
  const items: FlowItem[] = []
  if (ownFork) {
    items.push({
      name: 'Fork issue',
      label: `${ownFork}#${t.number}`,
      url: t.issue_url || null,
      pending: null,
    })
  }
  // Until promotion the ticket's pull request is the one inside the fork.
  const forkPr = promotion?.fork_pr ?? (promoted ? null : t.pr_number)
  items.push(
    item(web, 'Fork pull request', fork, 'pull', forkPr, 'Opens when the work is first pushed'),
  )
  const upstreamIssue = promotion?.upstream_issue ?? (t.kind === 'github' ? t.number : null)
  items.push(
    item(
      web,
      'Upstream issue',
      t.repo,
      'issues',
      upstreamIssue,
      'Created on promotion, once you approve its text',
    ),
  )
  items.push(
    item(
      web,
      'Upstream pull request',
      t.repo,
      'pull',
      promotion?.upstream_pr,
      'Opens on promotion, once you approve its text',
    ),
  )
  return items
}

/** Whether the ticket offers Promote: open fork-first work not promoted yet. */
export function offersPromote(t: Pick<Ticket, 'state' | 'data' | 'fork_first'>): boolean {
  return t.fork_first && isOpen(t) && impl(t) !== null && !isPromoted(t)
}

/**
 * Whether the ticket offers the "Work on the fork first" switch: an open
 * implementation of a GitHub issue (or a fork issue, where it stays on) in a
 * project with a fork, or one already switched on. Whether it can change now
 * is the daemon's `fork_first_refusal`.
 */
export function offersForkFirst(
  t: Pick<Ticket, 'state' | 'data' | 'fork_first' | 'kind' | 'origin'>,
  project: Pick<ProjectSettings, 'fork'> | undefined,
): boolean {
  if (!isOpen(t) || !impl(t) || isPromoted(t)) return false
  if (t.kind !== 'github' && !forkOfKind(t.kind)) return false
  if (t.origin === 'adopted') return false
  return t.fork_first || Boolean(project?.fork)
}
