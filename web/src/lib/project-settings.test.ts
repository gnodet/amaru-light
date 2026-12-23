import { describe, expect, it } from 'vitest'
import {
  withCleanAfter,
  withCleanRun,
  changedSections,
  cleaned,
  forkWorkHint,
  isSpan,
  newProject,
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

  it('refuses promote and fork issues as the daemon does', () => {
    const p = base()
    const promote = { ...p, promote: 'on_ready' as const }
    const forkIssues = { ...p, intake: { ...p.intake, fork_issues: true } }
    expect(forkWorkHint(p)).toMatch(/Needs a fork/)
    expect(settingsProblem(promote)).toBe('Promote needs a fork to work on first.')
    expect(settingsProblem(forkIssues)).toBe('Fork issues needs a fork to work on first.')
    const forked = { ...p, fork: 'bot/web-app' }
    expect(forkWorkHint(forked)).toBeNull()
    expect(settingsProblem({ ...promote, fork: 'bot/web-app' })).toBeNull()
    expect(settingsProblem({ ...forkIssues, fork: 'bot/web-app' })).toBeNull()
    const both = { ...promote, intake: forkIssues.intake, fork: 'bot/web-app' }
    const jira = withSource(both, 'jira', { jira: null, tickets_from: null })
    const filled = { ...jira, jira: { ...jira.jira!, url: 'https://x.io', project: 'WEB' } }
    expect(forkWorkHint(filled)).toMatch(/GitHub issues/)
    expect(settingsProblem(filled)).toMatch(/^Promote and Fork issues work on GitHub issues/)
    const other = { ...both, tickets_from: 'acme/lib' }
    expect(settingsProblem(other)).toMatch(/not with Jira or another repository/)
    // Off, neither needs a fork.
    expect(settingsProblem({ ...p, promote: null })).toBeNull()
  })

  it('counts promote as a change of the repository section', () => {
    const p = base()
    expect(changedSections(p, { ...p, promote: null })).toEqual([])
    expect(changedSections(p, { ...p, promote: 'on_ready' })).toEqual(['repository'])
    const intake = { ...p.intake, fork_issues: true }
    expect(changedSections(p, { ...p, intake })).toEqual(['intake'])
  })

  it('names the sections that changed', () => {
    const p = base()
    expect(changedSections(p, p)).toEqual([])
    const next = { ...p, base_branch: 'dev', review: { ...p.review, respond: false } }
    expect(changedSections(p, next)).toEqual(['repository', 'review'])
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

  it('flags only the lifecycle area whose fields change', () => {
    const p = base()
    // Plan mode and the plan row are the Plan area.
    expect(changedSections(p, { ...p, plan: 'on' as const })).toEqual(['plan'])
    // Escalates is the Implementation area.
    expect(
      changedSections(p, { ...p, effort: { default: 'balanced', max: 'max', escalate: true } }),
    ).toEqual(['implementation'])
    // The default level is a Triage bound.
    expect(
      changedSections(p, { ...p, effort: { default: 'lite', max: 'max', escalate: false } }),
    ).toEqual(['triage'])
    // Risky paths are a Review concern.
    expect(
      changedSections(p, {
        ...p,
        effort: { default: 'balanced', max: 'max', escalate: false, risk_paths: ['src/**'] },
      }),
    ).toEqual(['review'])
  })

  it('editing the plan row leaves triage and implementation clean', () => {
    const p = base()
    const next = {
      ...p,
      effort: {
        default: 'balanced' as const,
        max: 'max' as const,
        escalate: false,
        agents: { plan: { max: 'profile:architect' } },
      },
    }
    expect(changedSections(p, next)).toEqual(['plan'])
  })

  it('does not count filling in the effort defaults as a change', () => {
    const p = base()
    const filled = {
      ...p,
      effort: { default: 'balanced' as const, max: 'max' as const, escalate: false },
    }
    expect(changedSections(p, filled)).toEqual([])
  })

  it('does not count an emptied matrix cell as a change', () => {
    const p = base()
    const empty = {
      ...p,
      effort: {
        default: 'balanced' as const,
        max: 'max' as const,
        escalate: false,
        agents: { plan: { lite: '' } },
      },
    }
    expect(changedSections(p, empty)).toEqual([])
  })

  it('cleans the effort block: empty triage, globs and agents go', () => {
    const p = {
      ...base(),
      effort: {
        default: 'balanced' as const,
        max: 'max' as const,
        escalate: false,
        triage: '  ',
        risk_paths: ['', 'src/**'],
        agents: { plan: { lite: '' }, review: { max: 'profile:reviewer' } },
      },
    }
    const c = cleaned(p)
    expect(c.effort?.triage).toBeNull()
    expect(c.effort?.risk_paths).toEqual(['src/**'])
    expect(c.effort?.agents).toEqual({ review: { max: 'profile:reviewer' } })
  })

  it('refuses the effort the daemon would', () => {
    expect(settingsProblem({ ...base(), plan: 'adaptive' })).toMatch(/triage/)
    expect(
      settingsProblem({ ...base(), effort: { default: 'max', max: 'balanced', escalate: false } }),
    ).toMatch(/below/)
  })
})
