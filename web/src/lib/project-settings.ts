import type {
  AttributionSettings,
  BackportSettings,
  EffortLevel,
  EffortPhase,
  EffortSettings,
  JiraSettings,
  Person,
  PrReviewSettings,
  ProjectSettings,
  ReviewFooters,
  TicketsWork,
} from '@/lib/api/types'

type Workspace = ProjectSettings['workspace']
import { isRepo } from '@/lib/setup'

/** Where a project's tickets come from. */
export type Source = 'repo' | 'other' | 'jira'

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
      broken_builds: false,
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
      comments: 'trusted',
      max_rounds: 5,
      fix_ci: true,
      resolve_threads: false,
      reaction: 'thumbs_up',
      rerequest: true,
      quiet_period: '10m',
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
  trusted_users: [],
})

/** What a project without `pr_review` settings has: it reviews none. */
export const noPrReview: PrReviewSettings = {
  enabled: false,
  labels: [],
  requested_from: [],
  agents: [],
  max_rounds: 1,
  quiet_period: '10m',
  verdict: false,
  access: 'read_only',
  footers: { approve: '', request_changes: '', comment: '' },
  own: false,
}

/** What a project without `backport` settings has: it takes none. */
export const noBackport: BackportSettings = { enabled: false, label_prefix: 'backport/' }

const footerHint =
  'The last line of the review. {{author}} is who opened the pull request. Empty: none.'
const needsVerdict = `${footerHint} Used only with "Approve or request changes" on.`

/** The footers of a review, and how the page names each. */
export const reviewFooters: { key: keyof ReviewFooters; label: string; hint: string }[] = [
  { key: 'approve', label: 'Footer when it approves', hint: needsVerdict },
  { key: 'request_changes', label: 'Footer when it requests changes', hint: needsVerdict },
  { key: 'comment', label: 'Footer when it only comments', hint: footerHint },
]

/** What a project without `attribution` settings has: its commits are by the bot. */
export const noAttribution: AttributionSettings = { author: null, co_authors: [] }

/** `login`, or `Name <email>` as Git writes it. */
export const personText = (p: Person): string =>
  typeof p === 'string' ? p : `${p.name} <${p.email}>`

/** Reads what `personText` writes; what is no name with an address stays as typed. */
export function person(text: string): Person {
  const [, name, email] = /^([^<>]+) <([^<>\s]+)>$/.exec(text) ?? []
  return name && email ? { name, email } : text
}

/** Why the commits cannot be by these people, or null. */
function attributionProblem(p: ProjectSettings): string | null {
  const { author, co_authors } = p.attribution ?? noAttribution
  const people = [...(author === null ? [] : [author]), ...co_authors]
  const wrong = people.find((who) =>
    typeof who === 'string'
      ? !/^[\w-]+(\[bot\])?$/.test(who)
      : !/[\p{L}\p{N}]/u.test(who.name) || !/^[^@]+@./.test(who.email),
  )
  if (wrong !== undefined)
    return `“${personText(wrong)}” is not a GitHub login or Name <email@example.com>.`
  const names = co_authors.map((c) => (typeof c === 'string' ? c : c.email).toLowerCase())
  if (new Set(names).size < names.length) return 'Name each co-author once.'
  return null
}

/** What a project without `effort` settings has. */
export const defaultEffort: EffortSettings = {
  default: 'balanced',
  max: 'max',
  triage: null,
  escalate: false,
  risk_paths: [],
  agents: {},
}

/** The effort levels, lowest first. */
export const LEVELS: readonly EffortLevel[] = ['lite', 'balanced', 'max']

/** The phase agents with one set, or left to the ticket's agent when `agent` is empty. */
export function withPhaseAgent(
  agents: EffortSettings['agents'],
  phase: EffortPhase,
  level: EffortLevel,
  agent: string,
): NonNullable<EffortSettings['agents']> {
  const levels = { ...agents?.[phase] }
  if (agent) levels[level] = agent
  else delete levels[level]
  const next = { ...agents, [phase]: levels }
  if (!Object.keys(levels).length) delete next[phase]
  return next
}

/** Why the plan and effort settings cannot be saved, or null. */
function effortProblem(p: ProjectSettings): string | null {
  const e = p.effort ?? defaultEffort
  if (LEVELS.indexOf(e.max) < LEVELS.indexOf(e.default))
    return 'The highest effort is not below the usual one.'
  if ((p.plan === 'adaptive' || p.review.self === 'adaptive') && !e.triage)
    return 'Choose the agent that judges the effort: the plan or the self-review goes by it.'
  return null
}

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
  const effort = effortProblem(p)
  if (effort) return effort
  const attribution = attributionProblem(p)
  if (attribution) return attribution
  for (const span of [p.step_timeout, p.idle_timeout])
    if (!isSpan(span)) return `“${span}” is not a duration such as 30m or 2h.`
  for (const c of p.checks) {
    if (!c.name.trim() || !c.run.trim()) return 'Every check needs a name and a command.'
    if (!isSpan(c.timeout)) return `“${c.timeout}” is not a duration such as 30m.`
  }
  return null
}

const none = (s: string | null) => (s?.trim() ? s.trim() : null)

const trimmed = (who: Person): Person =>
  typeof who === 'string' ? person(who.trim()) : { name: who.name.trim(), email: who.email }

const cleanedAttribution = (a: AttributionSettings): AttributionSettings => ({
  author: a.author === null || trimmed(a.author) === '' ? null : trimmed(a.author),
  co_authors: a.co_authors.map(trimmed),
})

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
      // The daemon reports builds in the project's own repository only.
      broken_builds: p.intake.broken_builds && sourceOf(p) === 'repo',
    },
    review: {
      ...p.review,
      reviewer_agent: p.review.self === 'other_agent' ? p.review.reviewer_agent : null,
    },
    ...(p.attribution ? { attribution: cleanedAttribution(p.attribution) } : {}),
  }
}

/** The sections of the settings page, in order. */
export const SECTIONS = [
  'repository',
  'attribution',
  'source',
  'intake',
  'agent',
  'accounts',
  'checks',
  'review',
  'effort',
  'pr_review',
  'backport',
  'workspace',
] as const
export type SectionKey = (typeof SECTIONS)[number]

const PICK: Record<SectionKey, (p: ProjectSettings) => unknown> = {
  repository: (p) => [
    p.base_branch,
    p.branch_prefix,
    p.fork,
    p.delete_merged_branches,
    p.promote ?? null,
  ],
  attribution: (p) => [p.attribution?.author ?? null, (p.attribution ?? noAttribution).co_authors],
  source: (p) => [p.jira, p.tickets_from, p.tickets_work ?? 'tests'],
  intake: (p) => p.intake,
  agent: (p) => [p.agent, p.step_timeout, p.idle_timeout],
  accounts: (p) => Boolean(p.own_accounts_only),
  checks: (p) => [p.checks, p.max_fix_rounds],
  review: (p) => p.review,
  effort: (p) => {
    const e = { ...defaultEffort, ...p.effort }
    return [p.plan ?? 'off', e.default, e.max, e.triage, e.escalate, e.risk_paths, e.agents]
  },
  pr_review: (p) => p.pr_review ?? noPrReview,
  backport: (p) => p.backport ?? noBackport,
  workspace: (p) => p.workspace,
}

/** The sections where `next` differs from `saved`, or `accounts` are to be limited. */
export function changedSections(
  saved: ProjectSettings,
  next: ProjectSettings,
  accounts: string[] = [],
): SectionKey[] {
  return SECTIONS.filter(
    (s) =>
      (s === 'accounts' && accounts.length > 0) ||
      JSON.stringify(PICK[s](saved)) !== JSON.stringify(PICK[s](next)),
  )
}

/** `pr_review.max_open` from what the field holds: a whole number of 1 or more,
 *  or `undefined`, no limit, for anything else. */
export function maxOpen(text: string): number | undefined {
  const n = Math.floor(Number(text))
  return text.trim() !== '' && Number.isFinite(n) && n >= 1 ? n : undefined
}
