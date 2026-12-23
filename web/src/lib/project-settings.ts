import type {
  EffortSettings,
  JiraSettings,
  LevelAgents,
  PhaseAgents,
  ProjectSettings,
  TicketsWork,
} from '@/lib/api/types'
import { effortProblem, LEVELS, PHASES } from '@/lib/effort'
import { isRepo } from '@/lib/setup'

type Workspace = ProjectSettings['workspace']

/** Where a project's tickets come from. */
export type Source = 'repo' | 'other' | 'jira'

/** The effort block the daemon fills in when a project declares none. */
const EFFORT_DEFAULTS: EffortSettings = { default: 'balanced', max: 'max', escalate: false }

/** The project with an effort block, so the editor and the diff see one even when it is absent. */
export function withEffortDefaults(p: ProjectSettings): ProjectSettings {
  return p.effort ? p : { ...p, effort: EFFORT_DEFAULTS }
}

/** A new project with the defaults the daemon would fill in (src/settings.rs). */
export function newProject(agent: string): ProjectSettings {
  return {
    repo: '',
    base_branch: 'main',
    fork: null,
    branch_prefix: 'amaru/',
    delete_merged_branches: true,
    jira: null,
    tickets_from: null,
    intake: {
      labels: ['amaru'],
      assignee: null,
      skip_labels: ['amaru:hold', 'needs-human'],
      priority_labels: [],
      analyze_label: null,
    },
    agent,
    step_timeout: '45m',
    idle_timeout: '30m',
    checks: [],
    max_fix_rounds: 3,
    review: {
      self: 'off',
      reviewer_agent: null,
      respond: true,
      reviewers: [],
      max_rounds: 5,
      fix_ci: true,
      resolve_threads: false,
      reaction: 'thumbs_up',
      rerequest: true,
      by: 'others',
    },
    workspace: { keep_blocked: '7d' },
  }
}

/**
 * The workspace with its clean command set to `run`: blank removes
 * `workspace.clean`, and a new command gets the daemon's defaults
 * (src/settings.rs) for what the form does not edit.
 */
export function withCleanRun(workspace: Workspace, run: string): Workspace {
  if (!run.trim()) return { ...workspace, clean: null }
  const was = workspace.clean
  return { ...workspace, clean: { run, timeout: was?.timeout ?? '10m', after: was?.after ?? '1h' } }
}

/** The workspace with the idle delay before the daemon frees build output. */
export function withCleanAfter(workspace: Workspace, after: string): Workspace {
  const clean = workspace.clean
  return clean ? { ...workspace, clean: { ...clean, after } } : workspace
}

export const emptyJira = (): JiraSettings => ({
  url: '',
  project: '',
  token_env: 'JIRA_TOKEN',
  user: null,
  jql: null,
  comment: true,
})

export function sourceOf(p: ProjectSettings): Source {
  if (p.jira) return 'jira'
  if (p.tickets_from !== null) return 'other'
  return 'repo'
}

/**
 * The project taking its tickets from `source`. What the other source held is
 * kept in `stash`, so switching back does not lose it before Save.
 */
export function withSource(
  p: ProjectSettings,
  source: Source,
  stash: {
    jira: JiraSettings | null
    tickets_from: string | null
    tickets_work?: TicketsWork
  },
): ProjectSettings {
  return {
    ...p,
    jira: source === 'jira' ? (p.jira ?? stash.jira ?? emptyJira()) : null,
    tickets_from: source === 'other' ? (p.tickets_from ?? stash.tickets_from ?? '') : null,
    tickets_work: source === 'other' ? (p.tickets_work ?? stash.tickets_work) : undefined,
  }
}

/** A duration as the daemon reads it: `0`, or digits and one of s, m, h, d. */
export const isSpan = (text: string) => /^(0|\d+[smhd])$/.test(text.trim())

/**
 * Why `promote` or `intake.fork_issues` cannot be set, or null when both
 * can: they need a fork, and work on the project's GitHub issues only. The
 * settings page disables them with this hint.
 */
export function forkWorkHint(p: Pick<ProjectSettings, 'fork' | 'jira' | 'tickets_from'>) {
  if (!p.fork?.trim()) return 'Needs a fork: set one in Repository.'
  if (p.jira || p.tickets_from !== null) return 'Only for GitHub issues of this repository.'
  return null
}

/** Mirrors `validate_promote` and `validate_fork_issues` in src/settings.rs. */
function promotionProblem(p: ProjectSettings): string | null {
  const hint = forkWorkHint(p)
  if (!hint) return null
  const set = [p.promote ? 'Promote' : null, p.intake.fork_issues ? 'Fork issues' : null].filter(
    Boolean,
  )
  if (set.length === 0) return null
  const what = set.join(' and ')
  const one = set.length === 1
  return p.fork?.trim()
    ? `${what} ${one ? 'works' : 'work'} on GitHub issues of this repository only, not with Jira or another repository.`
    : `${what} ${one ? 'needs' : 'need'} a fork to work on first.`
}

/** Why the settings cannot be saved, or null. Mirrors the daemon's checks. */
export function settingsProblem(p: ProjectSettings): string | null {
  if (!isRepo(p.repo)) return 'The repository is owner/name.'
  if (!p.base_branch.trim()) return 'Give a base branch.'
  if (p.fork !== null && !isRepo(p.fork)) return 'The fork is owner/name, or empty.'
  if (p.fork !== null && p.fork.toLowerCase() === p.repo.trim().toLowerCase())
    return 'The fork is another repository than this one.'
  const promotion = promotionProblem(p)
  if (promotion) return promotion
  if (!p.agent) return 'Choose an agent.'
  if (p.tickets_from !== null) {
    if (!isRepo(p.tickets_from)) return 'The ticket repository is owner/name.'
    if (p.tickets_from.toLowerCase() === p.repo.trim().toLowerCase())
      return 'Take tickets from another repository than this one.'
  }
  if (p.jira) {
    if (!/^https?:\/\//.test(p.jira.url)) return 'The Jira server is an http(s) URL.'
    if (!/^\w+$/.test(p.jira.project)) return 'The Jira project key is letters, digits and _.'
  } else if (!p.intake.labels.length && !p.intake.assignee)
    return 'Give an issue label or an assignee, so Amaru knows which issues to take.'
  if (p.review.self === 'other_agent' && !p.review.reviewer_agent)
    return 'Choose the agent that reviews.'
  const effort = effortProblem(p.plan ?? 'off', p.review.self, p.effort)
  if (effort) return effort
  for (const span of [p.step_timeout, p.idle_timeout])
    if (!isSpan(span)) return `“${span}” is not a duration such as 30m or 2h.`
  for (const c of p.checks) {
    if (!c.name.trim() || !c.run.trim()) return 'Every check needs a name and a command.'
    if (!isSpan(c.timeout)) return `“${c.timeout}” is not a duration such as 30m.`
  }
  return null
}

const none = (s: string | null) => (s?.trim() ? s.trim() : null)

/** One phase's row with empty cells dropped; `{}` when none is set. */
function cleanRow(byLevel: LevelAgents | undefined): LevelAgents {
  const kept: LevelAgents = {}
  if (byLevel) {
    for (const level of LEVELS) {
      const agent = byLevel[level]?.trim()
      if (agent) kept[level] = agent
    }
  }
  return kept
}

/** The agent matrix with empty cells and empty phases dropped. */
function cleanAgents(agents: PhaseAgents | undefined): PhaseAgents | undefined {
  if (!agents) return undefined
  const out: PhaseAgents = {}
  for (const phase of PHASES) {
    const kept = cleanRow(agents[phase])
    if (Object.keys(kept).length) out[phase] = kept
  }
  return Object.keys(out).length ? out : undefined
}

/** The effort block with an empty triage, empty globs and empty agents dropped. */
function cleanedEffort(e: EffortSettings): EffortSettings {
  return {
    ...e,
    triage: none(e.triage ?? null),
    risk_paths: e.risk_paths?.filter((g) => g.trim()),
    agents: cleanAgents(e.agents),
  }
}

/** The project with empty optional text turned into null, ready to send. */
export function cleaned(p: ProjectSettings): ProjectSettings {
  return {
    ...p,
    repo: p.repo.trim(),
    base_branch: p.base_branch.trim(),
    fork: none(p.fork),
    jira: p.jira
      ? {
          ...p.jira,
          url: p.jira.url.trim(),
          project: p.jira.project.trim(),
          user: none(p.jira.user),
          jql: none(p.jira.jql),
        }
      : null,
    tickets_from: p.tickets_from === null ? null : p.tickets_from.trim(),
    intake: {
      ...p.intake,
      assignee: none(p.intake.assignee),
      analyze_label: none(p.intake.analyze_label),
    },
    review: {
      ...p.review,
      reviewer_agent: p.review.self === 'other_agent' ? p.review.reviewer_agent : null,
    },
    effort: p.effort ? cleanedEffort(p.effort) : undefined,
  }
}

/** The sections of the settings page, in the ticket's lifecycle order. */
export const SECTIONS = [
  'repository',
  'source',
  'intake',
  'agent',
  'accounts',
  'triage',
  'plan',
  'implementation',
  'checks',
  'review',
  'workspace',
] as const
export type SectionKey = (typeof SECTIONS)[number]

// Each area's own fields, so editing one does not mark another dirty. A project
// with no effort block reads the same as one filled with the daemon's defaults,
// and empty matrix cells are normalised the way `cleaned` drops them.
const PICK: Record<SectionKey, (p: ProjectSettings) => unknown> = {
  repository: (p) => [
    p.base_branch,
    p.branch_prefix,
    p.fork,
    p.delete_merged_branches,
    p.promote ?? null,
  ],
  source: (p) => [p.jira, p.tickets_from, p.tickets_work ?? 'tests'],
  intake: (p) => p.intake,
  agent: (p) => [p.agent, p.step_timeout, p.idle_timeout],
  accounts: (p) => Boolean(p.own_accounts_only),
  triage: (p) => {
    const e = withEffortDefaults(p).effort!
    return [none(e.triage ?? null), e.default, e.max]
  },
  plan: (p) => [p.plan ?? 'off', cleanRow(withEffortDefaults(p).effort!.agents?.plan)],
  implementation: (p) => {
    const e = withEffortDefaults(p).effort!
    return [cleanRow(e.agents?.implement), e.escalate]
  },
  checks: (p) => [p.checks, p.max_fix_rounds],
  review: (p) => {
    const e = withEffortDefaults(p).effort!
    return [p.review, cleanRow(e.agents?.review), (e.risk_paths ?? []).filter((g) => g.trim())]
  },
  workspace: (p) => p.workspace,
}

/** The sections where `next` differs from `saved`. */
export function changedSections(saved: ProjectSettings, next: ProjectSettings): SectionKey[] {
  return SECTIONS.filter((s) => JSON.stringify(PICK[s](saved)) !== JSON.stringify(PICK[s](next)))
}
