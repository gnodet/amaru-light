import { describe, expect, it } from 'vitest'
import type { AccessReport, SetupCheck } from './api/types'
import { accessBadge, accessToast, jiraBadge, jiraCheck, summarize } from './access'

const check = (id: string, status: SetupCheck['status'], detail = ''): SetupCheck => ({
  id,
  label: id,
  status,
  detail,
})

const report = (...checks: SetupCheck[]): AccessReport => ({
  checked_at: '2026-12-17T10:00:00Z',
  checks,
})

describe('summarize', () => {
  it('is unknown before any check', () => {
    expect(summarize(null)).toEqual({ status: 'unknown', problems: [] })
  })

  it('is ok when every check is', () => {
    expect(summarize(report(check('github:repo', 'ok'), check('jira', 'ok')))).toEqual({
      status: 'ok',
      problems: [],
    })
  })

  it('takes the worst check and lists failures first', () => {
    const s = summarize(
      report(check('github:repo', 'ok'), check('github:push', 'warn'), check('jira', 'fail')),
    )
    expect(s.status).toBe('fail')
    expect(s.problems.map((c) => c.id)).toEqual(['jira', 'github:push'])
  })

  it('warns when nothing fails', () => {
    expect(summarize(report(check('github:bot', 'warn'))).status).toBe('warn')
  })
})

describe('accessBadge', () => {
  it('says the project was not checked yet', () => {
    expect(accessBadge('unknown')).toEqual({ tone: 'muted', label: 'not checked' })
    expect(accessBadge('fail').tone).toBe('destructive')
  })
})

describe('jiraCheck', () => {
  it('finds the Jira check', () => {
    expect(jiraCheck(report(check('github:repo', 'ok'), check('jira', 'fail')))?.status).toBe(
      'fail',
    )
    expect(jiraCheck(report(check('github:repo', 'ok')))).toBeUndefined()
    expect(jiraCheck(null)).toBeUndefined()
  })
})

describe('accessToast', () => {
  it('names the first problem and counts the others', () => {
    const t = accessToast(
      'me/app',
      report(check('github:push', 'warn', 'no fork yet'), check('jira', 'fail', '403')),
    )
    expect(t).toEqual({
      ok: false,
      title: 'me/app: access fails',
      detail: 'jira: 403 (and 1 more)',
    })
  })

  it('says all is well, naming no tracker the project lacks', () => {
    expect(accessToast('me/app', report(check('github:repo', 'ok')))).toEqual({
      ok: true,
      title: 'me/app: access works',
    })
  })
})

describe('jiraBadge', () => {
  const jira = (status: SetupCheck['status'], detail: string) =>
    report(check('github:repo', 'ok'), check('jira', status, detail))

  it('signs in with a token', () => {
    expect(jiraBadge(jira('ok', 'signed in as bot'), true)?.label).toBe('signs in')
  })

  it('only reads without a token, which is not a sign-in', () => {
    const badge = jiraBadge(jira('ok', 'Jira 9 without a token: reads only'), false)
    expect(badge).toMatchObject({ tone: 'muted', label: 'reads only' })
  })

  it('says a failure fails, without blaming the token', () => {
    const badge = jiraBadge(jira('fail', 'Could not resolve host'), true)
    expect(badge).toMatchObject({ tone: 'destructive', label: 'fails' })
  })

  it('shows nothing before a check or without Jira', () => {
    expect(jiraBadge(null, true)).toBeNull()
    expect(jiraBadge(report(check('github:repo', 'ok')), true)).toBeNull()
  })
})
