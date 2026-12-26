import { describe, expect, it } from 'vitest'
import {
  withCleanAfter,
  withCleanRun,
  changedSections,
  cleaned,
  isSpan,
  newProject,
  noPrReview,
  settingsProblem,
  sourceOf,
  withSource,
} from './project-settings'

const base = () => ({ ...newProject('claude'), repo: 'acme/web-app' })

describe('project settings', () => {
  it('starts with the defaults the daemon fills in', () => {
    const p = base()
    expect(settingsProblem(p)).toBeNull()
    expect(sourceOf(p)).toBe('repo')
    expect(p.intake.skip_labels).toEqual(['amaru:hold', 'needs-human'])
  })

  it('switches the source and keeps what the other one held', () => {
    const jira = withSource(base(), 'jira', { jira: null, tickets_from: null })
    expect(sourceOf(jira)).toBe('jira')
    expect(jira.jira?.token_env).toBe('JIRA_TOKEN')
    const filled = { ...jira, jira: { ...jira.jira!, url: 'https://x.io', project: 'WEB' } }
    const other = withSource(filled, 'other', { jira: filled.jira, tickets_from: null })
    expect(other.jira).toBeNull()
    expect(other.tickets_from).toBe('')
    const back = withSource(other, 'jira', { jira: filled.jira, tickets_from: '' })
    expect(back.jira?.project).toBe('WEB')
  })

  it('keeps the work on tickets of another repository only while they come from it', () => {
    const other = { ...withSource(base(), 'other', { jira: null, tickets_from: 'acme/issues' }) }
    const implement = { ...other, tickets_work: 'implement' as const }
    expect(changedSections(other, implement)).toContain('source')
    const repo = withSource(implement, 'repo', { jira: null, tickets_from: 'acme/issues' })
    expect(repo.tickets_work).toBeUndefined()
    const back = withSource(repo, 'other', {
      jira: null,
      tickets_from: 'acme/issues',
      tickets_work: 'implement',
    })
    expect(back.tickets_work).toBe('implement')
    expect(back.tickets_from).toBe('acme/issues')
  })

  it('refuses what the daemon refuses', () => {
    const p = base()
    expect(settingsProblem({ ...p, repo: 'nope' })).toMatch(/owner\/name/)
    expect(settingsProblem({ ...p, tickets_from: 'acme/web-app' })).toMatch(/another/)
    expect(settingsProblem({ ...p, fork: p.repo.toUpperCase() })).toMatch(/fork is another/)
    expect(settingsProblem({ ...p, intake: { ...p.intake, labels: [] } })).toMatch(/label/)
    const jira = {
      ...p,
      intake: { ...p.intake, labels: [] },
      jira: {
        ...withSource(p, 'jira', { jira: null, tickets_from: null }).jira!,
        url: 'ftp://x',
        project: 'WEB',
      },
    }
    expect(settingsProblem(jira)).toMatch(/http/)
    // A Jira project needs no label.
    expect(settingsProblem({ ...jira, jira: { ...jira.jira, url: 'https://x.io' } })).toBeNull()
    expect(settingsProblem({ ...p, review: { ...p.review, self: 'other_agent' } })).toMatch(
      /review/,
    )
    expect(settingsProblem({ ...p, step_timeout: '1h30m' })).toMatch(/duration/)
  })

  it('reads durations as the daemon does', () => {
    expect(['0', '45m', '2h', '7d', '30s'].every(isSpan)).toBe(true)
    expect(['', '1h30m', 'm', '5 m'].some(isSpan)).toBe(false)
  })

  it('sends empty optional text as null', () => {
    const p = { ...base(), fork: ' ', intake: { ...base().intake, assignee: '' } }
    const c = cleaned(p)
    expect(c.fork).toBeNull()
    expect(c.intake.assignee).toBeNull()
  })

  it('names the sections that changed', () => {
    const p = base()
    expect(changedSections(p, p)).toEqual([])
    const next = { ...p, base_branch: 'dev', review: { ...p.review, respond: false } }
    expect(changedSections(p, next)).toEqual(['repository', 'review'])
    // A project without the section reviews none: turning it on and off is no change.
    expect(changedSections(p, { ...p, pr_review: noPrReview })).toEqual([])
    const reviews = { ...p, pr_review: { ...noPrReview, enabled: true } }
    expect(changedSections(p, reviews)).toEqual(['pr_review'])
    const kept = { ...p, delete_merged_branches: false }
    expect(changedSections(p, kept)).toEqual(['repository'])
  })
})

describe('workspace clean command', () => {
  const plain = { keep_blocked: '7d' }

  it('sets a command with the daemon defaults, and keeps what it had', () => {
    const set = withCleanRun(plain, 'cargo clean')
    expect(set).toEqual({
      keep_blocked: '7d',
      clean: { run: 'cargo clean', timeout: '10m', after: '1h' },
    })
    const tuned = withCleanAfter(set, '1d')
    expect(withCleanRun(tuned, 'mvn -q clean').clean).toEqual({
      run: 'mvn -q clean',
      timeout: '10m',
      after: '1d',
    })
  })

  it('removes it when blank, and has no delay without a command', () => {
    expect(withCleanRun(withCleanRun(plain, 'cargo clean'), '  ').clean).toBeNull()
    expect(withCleanAfter(plain, '1d')).toEqual(plain)
  })
})
