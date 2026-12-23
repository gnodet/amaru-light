import { describe, expect, it } from 'vitest'
import { githubUrl, parseRef } from './github'

describe('githubUrl', () => {
  it('is github.com unless the daemon names another host', () => {
    expect(githubUrl(undefined)).toBe('https://github.com')
    expect(githubUrl('')).toBe('https://github.com')
    expect(githubUrl('github.example.com')).toBe('https://github.example.com')
  })
})

describe('parseRef', () => {
  const gh = 'https://github.com'
  const ghes = 'https://github.example.com'

  it('reads short references on every instance', () => {
    expect(parseRef(' me/app#42 ', gh)).toEqual({ repo: 'me/app', number: 42 })
    expect(parseRef('me/app#42', ghes)).toEqual({ repo: 'me/app', number: 42 })
    expect(parseRef('app#42', gh)).toBeNull()
    expect(parseRef('me/app#x', gh)).toBeNull()
  })

  it('reads URLs of the configured instance only', () => {
    expect(parseRef('https://github.com/me/app/pull/7', gh)).toEqual({ repo: 'me/app', number: 7 })
    expect(parseRef('https://GitHub.Example.com/me/app/issues/7', ghes)).toEqual({
      repo: 'me/app',
      number: 7,
    })
    expect(parseRef('https://github.com/me/app/issues/7', ghes)).toBeNull()
    expect(parseRef('https://github.com/me/app/x/issues/7', gh)).toBeNull()
  })
})
