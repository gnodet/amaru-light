import { expect, it } from 'vitest'
import type { EffortSettings } from './api/types'
import { effortAgents, effortSourceLabel, levelLabel, planLabel } from './effort'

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
