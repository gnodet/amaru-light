import { describe, expect, it } from 'vitest'
import type { AgentOption, ProfileResource, Resource } from './api/types'
import {
  cleanList,
  diagnosisTitle,
  emptyRole,
  extraResources,
  groupOptions,
  inPrompt,
  isResourceKind,
  isRoleTab,
  kindPlural,
  ROLE_TABS,
  TAB_KIND,
  filterLinked,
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
  it('accepts the eight sections of a role page only', () => {
    expect(ROLE_TABS).toEqual([
      'overview',
      'instructions',
      'skills',
      'playbooks',
      'knowledge',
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
