import { expect, it } from 'vitest'
import { effortSourceLabel, levelLabel } from './effort'

it('names effort levels', () => {
  expect(levelLabel('lite')).toBe('Lite')
  expect(levelLabel('balanced')).toBe('Balanced')
  expect(levelLabel('max')).toBe('Max')
})

it('names where a level came from', () => {
  expect(effortSourceLabel('triage')).toBe('triage')
  expect(effortSourceLabel('user')).toBe('a person')
  expect(effortSourceLabel('escalated')).toBe('escalation')
  expect(effortSourceLabel('default')).toContain('default')
})
