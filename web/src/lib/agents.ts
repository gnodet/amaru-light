// Pure helpers for the Agents pages: roles, resources, profiles, runtimes
// and accounts.

import type {
  Account,
  AccountIdentity,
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

/** Role · runtime · model · account, as far as the option has them. */
export function optionSummary(o: AgentOption): string {
  if (o.kind === 'runtime') {
    return [o.runtime, o.model, 'default sign-in'].filter(Boolean).join(' · ')
  }
  return [o.role, o.runtime, o.model ?? 'CLI default model', o.account ?? 'default sign-in']
    .filter(Boolean)
    .join(' · ')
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

/**
 * Who an account is signed in as, on one line: `email · organization · plan`,
 * or the last characters of its API key. Empty when nothing is known.
 */
export function identityLine(identity: AccountIdentity | null | undefined): string {
  if (!identity) return ''
  const plan = identity.plan ? identity.plan.charAt(0).toUpperCase() + identity.plan.slice(1) : ''
  const parts = [identity.email, identity.organization, plan].filter(Boolean)
  if (parts.length) return parts.join(' · ')
  return identity.key_hint ? `API key ····${identity.key_hint}` : ''
}

/**
 * The identity an account has after a status answer, as the daemon keeps
 * it: a status that could not run keeps the last one.
 */
export function identityAfter(
  last: AccountIdentity | null | undefined,
  status: LoginStatus,
): AccountIdentity | null {
  if (status.signed_in === null) return last ?? null
  return status.signed_in ? (status.identity ?? null) : null
}

/** The accounts whose status the daemon has not asked since it started. */
export function uncheckedIdentities(accounts: Account[]): string[] {
  return accounts.filter((a) => a.identity_checked === false && !a.error).map((a) => a.id)
}

/** Accounts signed in as one person in one organization. */
export interface SharedIdentity {
  email: string
  organization: string
  accounts: Account[]
}

/**
 * The accounts of one driver signed in as the same person in the same
 * organization through different sign-ins. They share one usage limit, so
 * switching between them does not help. Built-in accounts of one driver
 * count as one sign-in, since runtimes share the CLI's own sign-in unless
 * one moves its directory; and an identity without an organization (Codex)
 * cannot tell two workspaces apart, so it never warns.
 */
export function sharedIdentities(accounts: Account[]): SharedIdentity[] {
  const groups = new Map<string, { shared: SharedIdentity; signIns: Set<string> }>()
  for (const a of accounts) {
    const email = a.identity?.email
    const organization = a.identity?.organization
    if (!email || !organization || a.error) continue
    const key = JSON.stringify([a.driver, email.toLowerCase(), organization])
    const group = groups.get(key) ?? {
      shared: { email, organization, accounts: [] },
      signIns: new Set<string>(),
    }
    group.shared.accounts.push(a)
    group.signIns.add(a.builtin ? `builtin:${a.driver}` : a.id)
    groups.set(key, group)
  }
  return [...groups.values()].filter((g) => g.signIns.size > 1).map((g) => g.shared)
}
