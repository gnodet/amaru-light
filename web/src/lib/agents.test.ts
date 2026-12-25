import { describe, expect, it } from 'vitest'
import type { Account, AgentOption, Profile, ProfileResource, Resource } from './api/types'
import {
  accountRefusal,
  cleanList,
  firstAllowed,
  goneRepos,
  identityAfter,
  identityLine,
  sharedIdentities,
  uncheckedIdentities,
  diagnosisTitle,
  emptyRole,
  extraResources,
  groupOptions,
  inPrompt,
  isResourceKind,
  isRoleTab,
  kindPlural,
  scopeLabel,
  ROLE_TABS,
  TAB_KIND,
  filterLinked,
  findProfiles,
  searchUnlinked,
  optionLabel,
  optionSummary,
  roleResourceOn,
  roleSpec,
  setRoleResource,
  sourceProblem,
} from './agents'

const profile: AgentOption = {
  key: 'profile:rev',
  label: 'Rev',
  kind: 'profile',
  role: 'Code Reviewer',
  runtime: 'claude',
  model: 'opus',
  account: 'Work',
}
const runtime: AgentOption = { key: 'codex', label: 'codex', kind: 'runtime', runtime: 'codex' }

describe('agent options', () => {
  it('groups profiles before runtimes', () => {
    const groups = groupOptions([runtime, profile])
    expect(groups.profiles).toEqual([profile])
    expect(groups.runtimes).toEqual([runtime])
  })

  it('summarises role, runtime, model and account', () => {
    expect(optionSummary(profile)).toBe('Code Reviewer · claude · opus · Work')
    expect(optionSummary({ ...profile, model: null, account: null })).toBe(
      'Code Reviewer · claude · CLI default model · default sign-in',
    )
    expect(optionSummary(runtime)).toBe('codex · default sign-in')
  })

  it('labels a key, or shows it when unknown', () => {
    expect(optionLabel([profile], 'profile:rev')).toBe('Rev')
    expect(optionLabel([profile], 'gone')).toBe('gone')
  })
})

describe('roles', () => {
  it('cleans list items', () => {
    expect(cleanList([' a ', '', '  ', 'b'])).toEqual(['a', 'b'])
  })

  it('copies a role spec without the stored fields', () => {
    const role = { ...emptyRole('X'), id: 'x', builtin: true, resources: [], created_at: '' }
    const spec = roleSpec(role)
    expect(spec).toEqual(emptyRole('X'))
    expect('id' in spec).toBe(false)
  })
})

describe('resources', () => {
  it('knows the kinds and which go into the prompt', () => {
    expect(isResourceKind('playbook')).toBe(true)
    expect(isResourceKind('nope')).toBe(false)
    expect(inPrompt('instructions')).toBe(true)
    expect(inPrompt('skill')).toBe(false)
  })

  it('turns role resources off and back on for every project', () => {
    const extra: ProfileResource = { resource: 'adr', project: 'me/app', active: true }
    let links = setRoleResource([extra], 'review', false)
    expect(roleResourceOn(links, 'review')).toBe(false)
    expect(extraResources(links)).toEqual([extra])
    links = setRoleResource(links, 'review', true)
    expect(links).toEqual([extra])
  })
})

describe('install diagnoses', () => {
  it('names each kind', () => {
    expect(diagnosisTitle({ kind: 'permission', summary: '', hint: '' })).toMatch(/permission/)
    expect(diagnosisTitle({ kind: 'not_on_path', summary: '', hint: '' })).toMatch(/PATH/)
  })
})

describe('knowledge sources', () => {
  it('takes repository paths and https addresses only', () => {
    for (const ok of ['', 'docs/adr', 'https://example.com/x']) expect(sourceProblem(ok)).toBeNull()
    for (const bad of ['/etc/passwd', '../x', 'docs/../../x', 'http://x', 'C:/x'])
      expect(sourceProblem(bad)).not.toBeNull()
  })
})

describe('isRoleTab', () => {
  it('accepts the nine sections of a role page only', () => {
    expect(ROLE_TABS).toEqual([
      'overview',
      'instructions',
      'skills',
      'playbooks',
      'knowledge',
      'mcp',
      'permissions',
      'evaluation',
      'profiles',
    ])
    for (const tab of ROLE_TABS) expect(isRoleTab(tab)).toBe(true)
    expect(isRoleTab('resources')).toBe(false)
    expect(isRoleTab(undefined)).toBe(false)
  })

  it('links each resource kind from one tab', () => {
    expect(TAB_KIND).toEqual({
      instructions: 'instructions',
      skills: 'skill',
      playbooks: 'playbook',
      knowledge: 'knowledge',
    })
    expect(kindPlural('knowledge')).toBe('Knowledge bases')
  })
})

const res = (id: string, name: string, kind: Resource['kind']): Resource => ({
  id,
  kind,
  name,
  description: '',
  version: 1,
  content: '',
  source: null,
  used_by: [],
  created_at: '',
  updated_at: '',
})
const pool = [
  res('review', 'Code Review', 'skill'),
  res('release', 'Release Checklist', 'playbook'),
  res('rust', 'Rust Style', 'instructions'),
  res('adr', 'Architecture decisions', 'knowledge'),
]

describe('searchUnlinked', () => {
  it('offers unlinked resources whose name has the query', () => {
    expect(searchUnlinked(pool, ['review'], 're').map((r) => r.id)).toEqual(['adr', 'release'])
    expect(searchUnlinked(pool, [], 'RUST').map((r) => r.id)).toEqual(['rust'])
  })
  it('offers nothing for a blank query', () => {
    expect(searchUnlinked(pool, [], '  ')).toEqual([])
  })
})

describe('filterLinked', () => {
  it('keeps linked resources by name and kind, ordered by kind', () => {
    const linked = ['review', 'rust', 'adr']
    expect(filterLinked(pool, linked, { name: '' }).map((r) => r.id)).toEqual([
      'review',
      'rust',
      'adr',
    ])
    expect(filterLinked(pool, linked, { name: 'style' }).map((r) => r.id)).toEqual(['rust'])
    expect(filterLinked(pool, linked, { name: '', kind: 'knowledge' }).map((r) => r.id)).toEqual([
      'adr',
    ])
  })
})

describe('findProfiles', () => {
  const profileOf = (
    id: string,
    name: string,
    role: string,
    role_name: string | null,
  ): Profile => ({
    id,
    key: `profile:${id}`,
    name,
    role,
    role_name,
    runtime: 'claude',
    model: null,
    reasoning_effort: null,
    account: null,
    account_name: null,
    resources: [],
    mcp_servers: [],
    used_by: [],
    created_at: '',
    updated_at: '',
  })
  const planner = profileOf('p-1', 'Planner', 'software-architect', 'Software Architect')
  const coder = profileOf('coder', 'Fast hands', 'engineer', null)
  const found = (query: string) => findProfiles([planner, coder], query).map((p) => p.id)

  it('finds a profile by its name, its key or its role', () => {
    expect(found(' planner ')).toEqual(['p-1'])
    expect(found('profile:coder')).toEqual(['coder'])
    expect(found('architect')).toEqual(['p-1'])
    expect(found('Engineer')).toEqual(['coder'])
    expect(found('reviewer')).toEqual([])
  })

  it('finds every profile without a query', () => {
    expect(found('  ')).toEqual(['p-1', 'coder'])
  })
})

describe('accountRefusal', () => {
  const project = { repo: 'acme/web' }
  it('lets an account open to any project run on a project that allows it', () => {
    expect(accountRefusal([], project)).toBeNull()
    expect(accountRefusal(undefined, project)).toBeNull()
  })
  it('refuses an open account on a project that takes only its own', () => {
    expect(accountRefusal([], { ...project, ownAccountsOnly: true })).toMatch(/only its own/)
  })
  it('lets a limited account run only on its projects, in any case', () => {
    expect(accountRefusal(['ACME/Web'], project)).toBeNull()
    expect(accountRefusal(['acme/web'], { ...project, ownAccountsOnly: true })).toBeNull()
    expect(accountRefusal(['acme/x'], project)).toBe('Only acme/x · not allowed on this project')
  })
})

describe('scopeLabel', () => {
  it('names where an account may run', () => {
    expect(scopeLabel([])).toBe('any project')
    expect(scopeLabel(['acme/x'])).toBe('only acme/x')
    expect(scopeLabel(['a/b', 'c/d'])).toBe('only 2 projects')
  })
})

describe('goneRepos', () => {
  it('names the repos of a list that are no longer configured, in any case', () => {
    expect(goneRepos(['acme/x', 'ACME/Web'], ['acme/web'])).toEqual(['acme/x'])
    expect(goneRepos(undefined, ['acme/web'])).toEqual([])
  })
})

const scoped = (key: string, projects: string[]) => ({ key, projects }) as unknown as AgentOption

describe('firstAllowed', () => {
  it('skips an agent whose account is limited to other projects', () => {
    const options = [scoped('profile:work', ['acme/x']), scoped('claude', [])]
    expect(firstAllowed(options, { repo: '' })?.key).toBe('claude')
  })
  it('falls back to the first when none may run', () => {
    const options = [scoped('profile:work', ['acme/x'])]
    expect(firstAllowed(options, { repo: '' })?.key).toBe('profile:work')
    expect(firstAllowed([], { repo: '' })).toBeUndefined()
  })
})

const account = (id: string, over: Partial<Account>): Account => ({
  id,
  name: id,
  builtin: false,
  driver: 'claude',
  provider: 'Anthropic',
  method: 'browser',
  runtime: 'claude',
  variable: null,
  login_command: null,
  key_login_command: null,
  logout_command: null,
  login: null,
  used_by: [],
  projects: [],
  created_at: null,
  ...over,
})

describe('account identities', () => {
  const who = { email: 'person@example.com', organization: 'Example Org', plan: 'team' }

  it('shows who an account is signed in as on one line', () => {
    expect(identityLine(who)).toBe('person@example.com · Example Org · Team')
    expect(identityLine({ email: 'person@example.com' })).toBe('person@example.com')
    expect(identityLine({ email: 'person@example.com', plan: 'plus' })).toBe(
      'person@example.com · Plus',
    )
    expect(identityLine({ key_hint: 'abcd' })).toBe('API key ····abcd')
    expect(identityLine({})).toBe('')
    expect(identityLine(null)).toBe('')
    expect(identityLine(undefined)).toBe('')
  })

  it('follows a status as the daemon does', () => {
    const other = { email: 'other@example.com' }
    expect(identityAfter(who, { signed_in: true, detail: '', identity: other })).toEqual(other)
    expect(identityAfter(who, { signed_in: true, detail: '' })).toBeNull()
    expect(identityAfter(who, { signed_in: false, detail: '' })).toBeNull()
    // A status that could not run keeps the last answer.
    expect(identityAfter(who, { signed_in: null, detail: 'timeout' })).toEqual(who)
    expect(identityAfter(undefined, { signed_in: null, detail: '' })).toBeNull()
  })

  it('warns about accounts signed in as the same person and organization', () => {
    const shared = sharedIdentities([
      account('a', { identity: who }),
      account('b', { identity: { ...who, email: 'Person@Example.com', plan: 'max' } }),
      account('c', { identity: { ...who, organization: 'Other Org' } }),
      account('d', { identity: who, driver: 'codex' }),
      account('e', { identity: { key_hint: 'abcd' } }),
      account('f', { identity: { key_hint: 'abcd' } }),
      account('g', {}),
    ])
    expect(shared).toHaveLength(1)
    expect(shared[0]?.accounts.map((a) => a.id)).toEqual(['a', 'b'])
    expect(shared[0]?.email).toBe('person@example.com')
    expect(shared[0]?.organization).toBe('Example Org')
  })

  it('counts the default sign-ins of one driver as one', () => {
    const builtin = (id: string) => account(id, { builtin: true, identity: who })
    expect(sharedIdentities([builtin('default:claude'), builtin('default:claude-opus')])).toEqual(
      [],
    )
    const shared = sharedIdentities([
      builtin('default:claude'),
      builtin('default:claude-opus'),
      account('work', { identity: who }),
    ])
    expect(shared[0]?.accounts.map((a) => a.id)).toEqual([
      'default:claude',
      'default:claude-opus',
      'work',
    ])
  })

  it('does not warn when the organization is unknown', () => {
    // Codex tells no workspace: one email in two workspaces has two limits.
    const plus = { email: 'person@example.com', plan: 'plus' }
    const team = { email: 'person@example.com', plan: 'team' }
    expect(
      sharedIdentities([
        account('a', { driver: 'codex', identity: plus }),
        account('b', { driver: 'codex', identity: team }),
      ]),
    ).toEqual([])
  })

  it('asks only for the accounts the daemon has not checked', () => {
    expect(
      uncheckedIdentities([
        account('a', { identity_checked: false }),
        account('b', { identity_checked: true }),
        account('c', {}),
        account('d', { identity_checked: false, error: 'no runtime' }),
      ]),
    ).toEqual(['a'])
  })

  it('does not warn about one account per person', () => {
    expect(sharedIdentities([account('a', { identity: who })])).toEqual([])
  })
})
