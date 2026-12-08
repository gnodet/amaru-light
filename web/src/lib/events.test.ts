import { expect, it } from 'vitest'
import { describe, outcome } from './events'

const event = (kind: string, payload: Record<string, unknown>) => ({
  id: 1,
  at: '2026-12-01T10:00:00Z',
  kind,
  payload,
})

it('reads state changes', () => {
  const v = describe(event('STATE', { from: 'QUEUED', to: 'PREPARING' }))
  expect(v.tone).toBe('state')
  expect(v.text).toBe('queued → preparing')
})

it('shows tool name and folds input', () => {
  const v = describe(event('AGENT_TOOL', { tool: 'Bash', input: 'cargo test\n--workspace' }))
  expect(v).toMatchObject({ tone: 'tool', text: 'Bash', fold: true, code: true })
  expect(v.detail).toBe('cargo test\n--workspace')
})

it('shows tool name without input', () => {
  const v = describe(event('AGENT_TOOL', { tool: 'Bash' }))
  expect(v).toMatchObject({ tone: 'tool', text: 'Bash', code: true })
  expect(v.detail).toBeUndefined()
})

it('shows tool with input and output', () => {
  const v = describe(event('AGENT_TOOL', { tool: 'Bash', input: 'ls -la', output: 'file.txt' }))
  expect(v).toMatchObject({ tone: 'tool', text: 'Bash', fold: true, code: true })
  expect(v.detail).toContain('ls -la')
  expect(v.detail).toContain('file.txt')
})

it('describes the guard and sign-in events', () => {
  expect(describe(event('GUARD_REJECTED', { what: 'issue body', why: 'injection' }))).toMatchObject(
    { tone: 'bad', text: 'Stopped by the guard: issue body', detail: 'injection' },
  )
  expect(describe(event('AGENT_SIGNED_OUT', { agent: 'claude', detail: 'x' })).tone).toBe('bad')
  expect(describe(event('AGENT_RETRY', { notice: 'rate limited' })).text).toContain('rate limited')
})

it('shows unknown events as data', () => {
  const v = describe(event('SOMETHING_NEW', { a: 1 }))
  expect(v.detail).toBe('{"a":1}')
})

it('reads Rust outcomes', () => {
  expect(outcome('Some(Done)')).toBe('done')
  expect(outcome('None')).toBe('no result reported')
})

it('names the profile, its runtime and the resource versions a turn used', () => {
  const v = describe(
    event('PROFILE_APPLIED', {
      profile: 'rev',
      name: 'Rev',
      role: 'code-reviewer',
      runtime: 'claude',
      model: 'opus',
      account: null,
      resources: [{ id: 'review', kind: 'skill', version: 2 }],
    }),
  )
  expect(v.text).toBe('Profile Rev (role code-reviewer) on claude · opus · default sign-in')
  expect(v.detail).toBe('Resources: review v2 (skill)')
})
