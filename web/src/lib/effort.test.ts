import { expect, it } from 'vitest'
import type { EffortSettings } from './api/types'
import {
  effortAgents,
  effortProblem,
  effortSourceLabel,
  levelLabel,
  levelRank,
  planLabel,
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
