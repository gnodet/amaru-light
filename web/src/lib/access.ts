// A project's access check (src/access.rs): what the page shows of it.

import type { AccessReport, CheckStatus, SetupCheck } from './api/types'

/** How a report came out overall: the worst of its checks, or `unknown`
 *  when no check ran since the daemon started. */
export type AccessStatus = 'ok' | 'warn' | 'fail' | 'unknown'

export interface AccessSummary {
  status: AccessStatus
  /** The checks that need a look, failures first. */
  problems: SetupCheck[]
}

const RANK: Record<CheckStatus, number> = { fail: 0, warn: 1, ok: 2, off: 3 }

export function summarize(report: AccessReport | null | undefined): AccessSummary {
  if (!report) return { status: 'unknown', problems: [] }
  const problems = report.checks
    .filter((c) => c.status === 'fail' || c.status === 'warn')
    .toSorted((a, b) => RANK[a.status] - RANK[b.status])
  const status = problems[0]?.status ?? 'ok'
  return { status: status === 'fail' || status === 'warn' ? status : 'ok', problems }
}

/** The badge of a status: its tone and its words. */
export function accessBadge(status: AccessStatus): {
  tone: 'success' | 'warning' | 'destructive' | 'muted'
  label: string
} {
  switch (status) {
    case 'ok':
      return { tone: 'success', label: 'works' }
    case 'warn':
      return { tone: 'warning', label: 'needs a look' }
    case 'fail':
      return { tone: 'destructive', label: 'fails' }
    case 'unknown':
      return { tone: 'muted', label: 'not checked' }
  }
}

/** The badge of one check. */
export function checkBadge(status: CheckStatus) {
  return accessBadge(status === 'off' ? 'unknown' : status)
}

/** The Jira check of a report, for the badge next to the token. */
export function jiraCheck(report: AccessReport | null | undefined): SetupCheck | undefined {
  return report?.checks.find((c) => c.id === 'jira')
}

/** The badge next to the Jira token: whether the last check signed in. A
 *  failure says "fails", not "refused": Jira may only be unreachable. Without
 *  a token Jira answers anonymously, which reads but never signs in. */
export function jiraBadge(
  report: AccessReport | null | undefined,
  tokenSet: boolean,
): { tone: 'success' | 'warning' | 'destructive' | 'muted'; label: string; title: string } | null {
  const check = jiraCheck(report)
  if (!check) return null
  if (check.status === 'ok' && !tokenSet)
    return { tone: 'muted', label: 'reads only', title: check.detail }
  if (check.status === 'ok') return { tone: 'success', label: 'signs in', title: check.detail }
  return { ...checkBadge(check.status), title: check.detail }
}

/** The toast after a check: a title, and the first problem when there is one. */
export function accessToast(repo: string, report: AccessReport) {
  const { status, problems } = summarize(report)
  if (status === 'ok') return { ok: true, title: `${repo}: access works` }
  const first = problems[0]
  const more = problems.length > 1 ? ` (and ${problems.length - 1} more)` : ''
  return {
    ok: false,
    title: `${repo}: access ${status === 'fail' ? 'fails' : 'needs a look'}`,
    detail: first ? `${first.label}: ${first.detail}${more}` : undefined,
  }
}
