import { describe, expect, it } from 'vitest'
import type { Project } from './api/types'
import { costsSearch, profileLabel, projectOptions } from './costs'

describe('costsSearch', () => {
  it('keeps a project named owner/name', () => {
    expect(costsSearch({ project: 'acme/widgets' })).toEqual({ project: 'acme/widgets' })
  })

  it('drops anything else', () => {
    for (const project of ['', 'acme', 'acme/', '/widgets', 'a/b/c', 'a b/c', 42, null]) {
      expect(costsSearch({ project })).toEqual({})
    }
  })
})

describe('profileLabel', () => {
  it('names a profile as it is called now', () => {
    expect(profileLabel({ profile_id: 'eng', name: 'Engineer' })).toBe('Engineer')
  })

  it('keeps the id of a deleted profile', () => {
    expect(profileLabel({ profile_id: 'eng', name: null })).toBe('eng (deleted)')
  })

  it('names turns without a profile', () => {
    expect(profileLabel({ profile_id: null, name: null })).toBe('No profile')
  })
})

describe('projectOptions', () => {
  const info = { projects: [{ repo: 'acme/web' }, { repo: 'acme/api' }] as Project[] }

  it('lists the configured projects', () => {
    expect(projectOptions(info)).toEqual(['acme/web', 'acme/api'])
    expect(projectOptions(info, 'acme/api')).toEqual(['acme/web', 'acme/api'])
    expect(projectOptions(undefined)).toEqual([])
  })

  it('adds a project that is no longer configured', () => {
    expect(projectOptions(info, 'acme/old')).toEqual(['acme/web', 'acme/api', 'acme/old'])
  })
})
