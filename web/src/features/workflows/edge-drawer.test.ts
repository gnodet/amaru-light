import { describe, expect, it } from 'vitest'
import type { WorkflowEdge } from '@/lib/api/workflow-types'
import { conditionMode } from './edge-drawer'

const edge = (extra: Partial<WorkflowEdge>): WorkflowEdge => ({
  id: 'e',
  from: 'c',
  to: 'done',
  ...extra,
})

describe('conditionMode', () => {
  it('reads an empty CEL expression as the CEL mode', () => {
    // The root cause of the regression: `cel: ''` is falsy but is still a
    // CEL edge, so the editor must open in CEL mode, not fall back to the
    // default branch.
    expect(conditionMode(edge({ cel: '' }))).toBe('cel')
    expect(conditionMode(edge({ cel: 'a.x == true' }))).toBe('cel')
  })

  it('reads a predicate edge as the predicate mode', () => {
    expect(conditionMode(edge({ when: { test: { path: 'a.x', op: 'eq', value: true } } }))).toBe(
      'predicate',
    )
  })

  it('reads an edge with neither as the default branch', () => {
    expect(conditionMode(edge({}))).toBe('default')
    expect(conditionMode(edge({ when: null, cel: null }))).toBe('default')
  })
})
