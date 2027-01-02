import { describe, expect, it } from 'vitest'
import {
  withCleanAfter,
  withCleanRun,
  changedSections,
  cleaned,
  defaultEffort,
  forkWorkHint,
  isSpan,
  maxOpen,
  newProject,
  noAttribution,
  noBackport,
  noPrReview,
  person,
  personText,
  settingsProblem,
  sourceOf,
  withPhaseAgent,
  withSource,
} from './project-settings'
import { lines } from './setup'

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

  it('watches the builds only while the issues are its own', () => {
    const p = { ...base(), intake: { ...base().intake, broken_builds: true } }
    expect(changedSections(base(), p)).toEqual(['intake'])
    expect(cleaned(p).intake.broken_builds).toBe(true)
    const jira = withSource(p, 'jira', { jira: null, tickets_from: null })
    expect(cleaned(jira).intake.broken_builds).toBe(false)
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

  it('needs an agent that judges the effort when something goes by it', () => {
    const p = base()
    expect(settingsProblem({ ...p, plan: 'adaptive' })).toMatch(/judges the effort/)
    const review = { ...p, review: { ...p.review, self: 'adaptive' as const } }
    expect(settingsProblem(review)).toMatch(/judges the effort/)
    const effort = { ...defaultEffort, triage: 'claude' }
    expect(settingsProblem({ ...review, plan: 'adaptive', effort })).toBeNull()
    const low = { ...defaultEffort, default: 'max' as const, max: 'lite' as const }
    expect(settingsProblem({ ...p, effort: low })).toMatch(/not below/)
  })

  it('sets and clears the agent of a phase', () => {
    const one = withPhaseAgent(undefined, 'review', 'max', 'profile:architect')
    expect(one).toEqual({ review: { max: 'profile:architect' } })
    const two = withPhaseAgent(one, 'plan', 'lite', 'claude')
    expect(withPhaseAgent(two, 'plan', 'lite', '')).toEqual(one)
    expect(withPhaseAgent(one, 'review', 'max', '')).toEqual({})
  })

  it('counts accounts to assign and the effort as changes', () => {
    const p = base()
    expect(changedSections(p, p, ['claude-work'])).toEqual(['accounts'])
    // A project without the section has the defaults.
    expect(changedSections(p, { ...p, plan: 'off', effort: defaultEffort })).toEqual([])
    expect(changedSections(p, { ...p, plan: 'on' })).toEqual(['effort'])
  })

  it('reads and writes who the commits are by', () => {
    const ann = { name: 'Ann B.', email: 'ann@example.com' }
    expect(person('Ann B. <ann@example.com>')).toEqual(ann)
    expect(personText(ann)).toBe('Ann B. <ann@example.com>')
    // Half typed, it stays as it is.
    for (const text of ['octocat', 'Ann ', 'Ann <ann@']) expect(personText(person(text))).toBe(text)
    const by = (author: string | null, ...co_authors: string[]) => ({
      ...base(),
      attribution: {
        author: author === null ? null : person(author),
        co_authors: co_authors.map(person),
      },
    })
    expect(settingsProblem(by('octocat', 'renovate[bot]', personText(ann)))).toBeNull()
    expect(settingsProblem(by('Ann B.'))).toMatch(/not a GitHub login/)
    expect(settingsProblem(by(null, 'Ann <ann>'))).toMatch(/not a GitHub login/)
    expect(settingsProblem(by(null, 'ann', 'Ann'))).toMatch(/once/)
    expect(cleaned(by(' ')).attribution).toEqual(noAttribution)
    // Pasted with a space after it.
    expect(cleaned(by(`${personText(ann)} `)).attribution?.author).toEqual(ann)
    // A name may hold a comma.
    const doe = { name: 'Doe, Ann', email: 'ann@example.com' }
    expect(lines(`octocat\n${personText(doe)}\n`).map(person)).toEqual(['octocat', doe])
    expect(changedSections(base(), by(null))).toEqual([])
    expect(changedSections(base(), by('octocat'))).toEqual(['attribution'])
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
    expect(settingsProblem({ ...p, promote: undefined })).toBeNull()
  })

  it('counts promote as a change of the repository section', () => {
    const p = base()
    expect(changedSections(p, { ...p, promote: undefined })).toEqual([])
    expect(changedSections(p, { ...p, promote: 'on_ready' })).toEqual(['repository'])
    const intake = { ...p.intake, fork_issues: true }
    expect(changedSections(p, { ...p, intake })).toEqual(['intake'])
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
    const backport = { ...noBackport, enabled: true }
    expect(changedSections(p, { ...p, backport: noBackport })).toEqual([])
    expect(changedSections(p, { ...p, backport })).toEqual(['backport'])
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

describe('maxOpen', () => {
  it('takes a whole number of 1 or more, and no limit for anything else', () => {
    expect(maxOpen('3')).toBe(3)
    expect(maxOpen('2.7')).toBe(2)
    for (const text of ['', ' ', '0', '-1', 'many']) expect(maxOpen(text)).toBeUndefined()
  })
})
