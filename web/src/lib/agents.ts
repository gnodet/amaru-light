// Pure helpers for the Agents pages: roles, resources, profiles, runtimes
// and accounts.

import type {
  Account,
  AgentOption,
  Diagnosis,
  LoginStatus,
  Profile,
  ProfileResource,
  Resource,
  ResourceKind,
  RoleSpec,
} from './api/types'

export const RESOURCE_KINDS: { kind: ResourceKind; label: string; plural: string }[] = [
  { kind: 'skill', label: 'Skill', plural: 'Skills' },
  { kind: 'instructions', label: 'Agent instructions', plural: 'Agent instructions' },
  { kind: 'playbook', label: 'Playbook', plural: 'Playbooks' },
  { kind: 'knowledge', label: 'Knowledge base', plural: 'Knowledge bases' },
]

export function kindLabel(kind: ResourceKind): string {
  return RESOURCE_KINDS.find((k) => k.kind === kind)?.label ?? kind
}

export function kindPlural(kind: ResourceKind): string {
  return RESOURCE_KINDS.find((k) => k.kind === kind)?.plural ?? kind
}

export function isResourceKind(value: unknown): value is ResourceKind {
  return RESOURCE_KINDS.some((k) => k.kind === value)
}

/** Whether a kind goes into the prompt; the others are files read when needed. */
export function inPrompt(kind: ResourceKind): boolean {
  return kind === 'instructions' || kind === 'playbook'
}

const DIAGNOSIS_TITLES: Record<Diagnosis['kind'], string> = {
  permission: 'No permission to install globally',
  network: 'The registry could not be reached',
  npm_missing: 'npm is not installed',
  bun_missing: 'bun is not installed',
  not_on_path: 'Installed, but not on the PATH',
  failed: 'The install failed',
}

export function diagnosisTitle(d: Diagnosis): string {
  return DIAGNOSIS_TITLES[d.kind] ?? 'The install failed'
}

/** The items of a list editor as saved: trimmed, blanks dropped. */
export function cleanList(list: string[]): string[] {
  return list.map((s) => s.trim()).filter(Boolean)
}

export function emptyRole(name = ''): RoleSpec {
  return {
    name,
    description: '',
    responsibilities: [],
    outcomes: [],
    boundaries: [],
    instructions: '',
    guidelines: '',
    principles: '',
    capabilities: [],
    files: 'read_write',
    commands: 'any',
    constraints: [],
    approvals: [],
    evaluation: { quality: [], deliverables: [], review: [], success: [] },
  }
}

/** The fields of a role, without what the store adds. */
export function roleSpec(role: RoleSpec): RoleSpec {
  const e = role.evaluation
  return {
    name: role.name,
    description: role.description,
    responsibilities: [...role.responsibilities],
    outcomes: [...role.outcomes],
    boundaries: [...role.boundaries],
    instructions: role.instructions,
    guidelines: role.guidelines,
    principles: role.principles,
    capabilities: [...role.capabilities],
    files: role.files,
    commands: role.commands,
    constraints: [...role.constraints],
    approvals: [...role.approvals],
    evaluation: {
      quality: [...e.quality],
      deliverables: [...e.deliverables],
      review: [...e.review],
      success: [...e.success],
    },
  }
}

/** The options of an agent select: profiles first, then runtimes. */
export function groupOptions(options: AgentOption[]): {
  profiles: AgentOption[]
  runtimes: AgentOption[]
} {
  return {
    profiles: options.filter((o) => o.kind === 'profile'),
    runtimes: options.filter((o) => o.kind === 'runtime'),
  }
}

/** Role · runtime · model · account, as far as the option has them, and
 *  `who` its account is signed in as. */
export function optionSummary(o: AgentOption, who?: string | null): string {
  const account = `${o.account ?? 'default sign-in'}${who && who !== o.account ? ` (${who})` : ''}`
  if (o.kind === 'runtime') {
    return [o.runtime, o.model, account].filter(Boolean).join(' · ')
  }
  return [o.role, o.runtime, o.model ?? 'CLI default model', account].filter(Boolean).join(' · ')
}

/** The label of an agent key, from the options; the key itself when unknown. */
export function optionLabel(options: AgentOption[], key: string): string {
  return options.find((o) => o.key === key)?.label ?? key
}

/** The profiles whose name, key or role holds what a person typed. */
export function findProfiles(profiles: Profile[], query: string): Profile[] {
  const needle = query.trim().toLowerCase()
  return profiles.filter((p) =>
    [p.name, p.key, p.role_name ?? p.role].some((text) => text.toLowerCase().includes(needle)),
  )
}

/** Who an account is signed in as, in short: the email, or the API key's end. */
export function signedInAs(s: LoginStatus | undefined): string | null {
  if (s?.email) return s.email
  if (!s?.api_key) return null
  return s.key_end ? `API key …${s.key_end}` : 'API key'
}

/** An account's name, and who it is signed in as unless the name says it. */
export function nameWithIdentity(name: string, s: LoginStatus | undefined): string {
  const who = signedInAs(s)
  return who && who !== name ? `${name} · ${who}` : name
}

const planLabel = (plan: string) => plan.charAt(0).toUpperCase() + plan.slice(1)

/** Email · organization · plan, as far as the CLI tells; null when it does not. */
export function identityLine(s: LoginStatus | undefined): string | null {
  // A personal organization is named after the email: say it once.
  const organization = s?.email && s.organization?.includes(s.email) ? null : s?.organization
  const parts = [s && signedInAs(s), organization, s?.plan && planLabel(s.plan)]
  return parts.filter(Boolean).join(' · ') || null
}

/**
 * The accounts signed in as the same person in the same organization, which
 * share one usage limit. The default sign-ins alone do not count: two runtimes
 * of one CLI share theirs on purpose.
 */
export function sharedSignIns(
  accounts: Account[],
  statuses: Record<string, LoginStatus>,
): Account[][] {
  const groups = new Map<string, Account[]>()
  for (const a of accounts) {
    const s = statuses[a.id]
    if (!s?.email) continue
    const key = JSON.stringify([a.driver, s.email.toLowerCase(), s.organization, s.plan])
    groups.set(key, [...(groups.get(key) ?? []), a])
  }
  return [...groups.values()].filter((g) => g.length > 1 && g.some((a) => !a.builtin))
}

/** Whether the profile uses a role resource in every project. */
export function roleResourceOn(links: ProfileResource[], id: string): boolean {
  return !links.some((l) => l.resource === id && l.project === null && !l.active)
}

/** Turn a role resource on or off for every project. */
export function setRoleResource(
  links: ProfileResource[],
  id: string,
  on: boolean,
): ProfileResource[] {
  const rest = links.filter((l) => !(l.resource === id && l.project === null && !l.active))
  return on ? rest : [...rest, { resource: id, project: null, active: false }]
}

/** The resources a profile adds beyond its role's. */
export function extraResources(links: ProfileResource[]): ProfileResource[] {
  return links.filter((l) => l.active)
}

/** A source the daemon takes: a path inside the repository, or an https address. */
export function sourceProblem(source: string): string | null {
  const s = source.trim()
  if (!s || s.startsWith('https://')) return null
  const bad = s.startsWith('/') || s.includes(':') || s.split('/').some((p) => p === '..')
  return bad ? 'Use a path inside the repository or an https:// address.' : null
}

/** The tabs of a role's page, in order, as the address names them. */
export const ROLE_TABS = [
  'overview',
  'instructions',
  'skills',
  'playbooks',
  'knowledge',
  'mcp',
  'permissions',
  'evaluation',
  'profiles',
] as const

export type RoleTab = (typeof ROLE_TABS)[number]

/** The kind of resource a role tab links, for the tabs that link one. */
export const TAB_KIND: Partial<Record<RoleTab, ResourceKind>> = {
  instructions: 'instructions',
  skills: 'skill',
  playbooks: 'playbook',
  knowledge: 'knowledge',
}

export function isRoleTab(value: unknown): value is RoleTab {
  return ROLE_TABS.includes(value as RoleTab)
}

const matches = (r: Resource, query: string) =>
  r.name.toLowerCase().includes(query.trim().toLowerCase())

/** The resources not linked yet whose name has `query`, by name; none for a blank query. */
export function searchUnlinked(
  resources: Resource[],
  linked: string[],
  query: string,
  limit = 8,
): Resource[] {
  if (!query.trim()) return []
  return resources
    .filter((r) => !linked.includes(r.id) && matches(r, query))
    .toSorted((a, b) => a.name.localeCompare(b.name))
    .slice(0, limit)
}

/** The linked resources, narrowed by name and kind, by kind then name. */
export function filterLinked(
  resources: Resource[],
  linked: string[],
  filter: { name: string; kind?: ResourceKind },
): Resource[] {
  const order = RESOURCE_KINDS.map((k) => k.kind)
  return resources
    .filter(
      (r) =>
        linked.includes(r.id) &&
        (!filter.kind || r.kind === filter.kind) &&
        (!filter.name.trim() || matches(r, filter.name)),
    )
    .toSorted(
      (a, b) => order.indexOf(a.kind) - order.indexOf(b.kind) || a.name.localeCompare(b.name),
    )
}

/** Where an agent's account may run, for the page: matches the daemon. */
export interface ProjectScope {
  repo: string
  /** The project takes only accounts limited to it. */
  ownAccountsOnly?: boolean
}

/**
 * Whether an account limited to `projects` (empty: any project) may run on
 * the project, or why not.
 */
export function accountRefusal(projects: string[] | undefined, scope: ProjectScope): string | null {
  const list = projects ?? []
  if (list.length === 0)
    return scope.ownAccountsOnly ? 'open to any project · this project takes only its own' : null
  const repo = scope.repo.toLowerCase()
  if (list.some((r) => r.toLowerCase() === repo)) return null
  return `Only ${list.join(', ')} · not allowed on this project`
}

/**
 * Who can review a project's changes: the profiles whose account may run on
 * it. Before there is one, the runtimes: choosing one makes its plain profile.
 */
export function reviewerOptions(options: AgentOption[], scope: ProjectScope): AgentOption[] {
  const allowed = options.filter((o) => !accountRefusal(o.projects, scope))
  const { profiles, runtimes } = groupOptions(allowed)
  return profiles.length ? profiles : runtimes
}

/** The options as they are once `accounts` are assigned to project `repo`. */
export function limitedTo(options: AgentOption[], accounts: string[], repo: string): AgentOption[] {
  if (!accounts.length) return options
  return options.map((o) =>
    o.account_id && accounts.includes(o.account_id)
      ? { ...o, projects: [...(o.projects ?? []), repo] }
      : o,
  )
}

/** A short label of where an account may run. */
export function scopeLabel(projects: string[] | undefined): string {
  const list = projects ?? []
  if (list.length === 0) return 'any project'
  return list.length === 1 ? `only ${list[0]}` : `only ${list.length} projects`
}

/** The repos of `projects` that are not among the configured `repos`. */
export function goneRepos(projects: string[] | undefined, repos: string[]): string[] {
  const known = new Set(repos.map((r) => r.toLowerCase()))
  return (projects ?? []).filter((r) => !known.has(r.toLowerCase()))
}

/** The first of `options` whose account may run on the project, else the first. */
export function firstAllowed(options: AgentOption[], scope: ProjectScope): AgentOption | undefined {
  return options.find((o) => !accountRefusal(o.projects, scope)) ?? options[0]
}
