import { expect, it } from 'vitest'
import type { EffortSettings } from './api/types'
import {
  effortAgents,
  effortProblem,
  effortSourceLabel,
  levelLabel,
  levelRank,
  manyLevels,
  planLabel,
  triageRuns,
} from './effort'

const effort = (over: Partial<EffortSettings> = {}): EffortSettings => ({
  default: 'balanced',
  max: 'max',
  escalate: false,
  ...over,
})

it('names levels, sources and the plan setting', () => {
  expect(levelLabel('balanced')).toBe('Balanced')
  expect(effortSourceLabel('triage')).toBe('triage')
  expect(planLabel('adaptive')).toContain('triage decides')
})

it('flattens the agent matrix in phase then level order, skipping holes', () => {
  const rows = effortAgents(
    effort({
      agents: {
        review: { lite: 'profile:triage', max: 'profile:opus-reviewer' },
        implement: { balanced: 'profile:coder' },
      },
    }),
  )
  expect(rows).toEqual([
    ['implement', 'balanced', 'profile:coder'],
    ['review', 'lite', 'profile:triage'],
    ['review', 'max', 'profile:opus-reviewer'],
  ])
})

it('orders levels lite < balanced < max', () => {
  expect(levelRank('lite')).toBeLessThan(levelRank('balanced'))
  expect(levelRank('balanced')).toBeLessThan(levelRank('max'))
})

it('accepts a default effort configuration', () => {
  expect(effortProblem('off', 'off', effort())).toBeNull()
  expect(effortProblem('off', 'off', undefined)).toBeNull()
})

it('refuses a ceiling below the default', () => {
  expect(effortProblem('off', 'off', effort({ default: 'max', max: 'balanced' }))).toContain(
    'must not be below',
  )
})

it('refuses adaptive plan without a triage agent', () => {
  expect(effortProblem('adaptive', 'off', effort())).toContain('triage')
  expect(effortProblem('adaptive', 'off', effort({ triage: 'profile:triage' }))).toBeNull()
})

it('refuses adaptive self-review without a triage agent', () => {
  expect(effortProblem('off', 'adaptive', effort())).toContain('triage')
  expect(effortProblem('off', 'adaptive', effort({ triage: '  ' }))).toContain('triage')
  expect(effortProblem('off', 'adaptive', effort({ triage: 'profile:triage' }))).toBeNull()
})

it('sees more than one level only across the filled matrix cells', () => {
  expect(manyLevels(undefined)).toBe(false)
  expect(manyLevels({ plan: { lite: 'a' }, implement: { lite: 'b' } })).toBe(false)
  expect(manyLevels({ plan: { lite: 'a' }, review: { max: 'b' } })).toBe(true)
  expect(manyLevels({ implement: { lite: 'a', max: '  ' } })).toBe(false)
})

it('knows when triage runs, like triage_needed', () => {
  // Adaptive plan or adaptive self-review always triage.
  expect(triageRuns('adaptive', 'off', effort())).toBe(true)
  expect(triageRuns('off', 'adaptive', effort())).toBe(true)
  // Several levels only triage when a triage agent is set.
  const many = effort({ agents: { plan: { lite: 'a' }, review: { max: 'b' } } })
  expect(triageRuns('off', 'off', many)).toBe(false)
  expect(triageRuns('off', 'off', { ...many, triage: 'profile:triage' })).toBe(true)
  // One level, no adaptive mode: the default level is used, no triage.
  expect(triageRuns('on', 'same_agent', effort({ triage: 'profile:triage' }))).toBe(false)
})
