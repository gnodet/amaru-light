import { describe, expect, it } from 'vitest'
import type { AgentNode, Graph, StepRun, SystemNode } from './api/workflow-types'
import {
  conditionPaths,
  edgeLabel,
  fallbackOf,
  freshId,
  fromFlow,
  issuesBy,
  layout,
  latestSteps,
  newNode,
  nextEdgeOn,
  parseValue,
  predicateRows,
  quickIssues,
  rowsPredicate,
  shownItems,
  toFlow,
  valueText,
  withAction,
  withContract,
} from './workflows'

const graph: Graph = {
  start: 'build',
  nodes: [
    {
      ...(newNode('agent', 'build', { x: 0, y: 0 }) as AgentNode),
      contract: { objective: 'Build it' },
    },
    newNode('terminal', 'done', { x: 300, y: 0 }),
  ],
  edges: [{ id: 'build-done', from: 'build', to: 'done', on: 'completed' }],
}

const step = (node: string, extra: Partial<StepRun> = {}): StepRun => ({
  id: 1,
  run_id: 1,
  node,
  visit: 1,
  attempt: 1,
  status: 'done',
  outcome: null,
  from_step: null,
  agent: null,
  created_at: '',
  started_at: null,
  finished_at: null,
  ...extra,
})

describe('graph conversion', () => {
  it('round-trips a graph through React Flow', () => {
    const flow = toFlow(graph)
    expect(flow.nodes.map((n) => n.id)).toEqual(['build', 'done'])
    expect(flow.nodes[0]!.data.start).toBe(true)
    flow.nodes[1]!.position = { x: 320.6, y: 10.2 }
    const back = fromFlow(flow.nodes, flow.edges, 'build')
    expect(back.nodes[1]!.position).toEqual({ x: 321, y: 10 })
    expect(back.edges).toEqual(graph.edges)
  })

  it('shows issues and the run on nodes and edges', () => {
    const issues = [{ node: 'build', edge: null, message: 'Bad' }]
    const steps = [step('build'), step('done', { id: 2, status: 'running' })]
    const flow = toFlow(graph, issues, steps)
    expect(flow.nodes[0]!.data.issues).toEqual(['Bad'])
    expect(flow.nodes[1]!.data.state).toBe('running')
    expect(flow.edges[0]!.data?.taken).toBe(true)
    expect(flow.edges[0]!.animated).toBe(true)
  })
})

describe('steps and issues', () => {
  it('keeps the latest visit and attempt of each node', () => {
    const latest = latestSteps([
      step('a', { id: 1, attempt: 1, status: 'failed' }),
      step('a', { id: 2, attempt: 2, status: 'running' }),
      step('b', { id: 3, visit: 2, attempt: 1 }),
      step('b', { id: 4, visit: 1, attempt: 3 }),
    ])
    expect(latest.get('a')?.id).toBe(2)
    expect(latest.get('b')?.id).toBe(3)
  })

  it('groups issues by node, edge and graph', () => {
    const by = issuesBy([
      { node: 'a', edge: null, message: 'x' },
      { node: null, edge: 'e', message: 'y' },
      { node: null, edge: null, message: 'z' },
    ])
    expect(by.nodes.get('a')).toEqual(['x'])
    expect(by.edges.get('e')).toEqual(['y'])
    expect(by.graph).toEqual(['z'])
  })
})

describe('editing', () => {
  it('finds an id not taken', () => {
    expect(freshId('agent', [])).toBe('agent')
    expect(freshId('agent', ['agent', 'agent-2'])).toBe('agent-3')
    expect(freshId('Review code!', [])).toBe('Review-code')
  })

  it('picks the first free outcome for a new connection', () => {
    const agent = graph.nodes[0]!
    expect(nextEdgeOn(agent, graph)).toBe('failed')
    expect(nextEdgeOn(newNode('fork', 'f'), graph)).toBe('completed')
  })

  it('keeps the boundaries of an implement step only', () => {
    const contract = { scope: 'Only the parser' }
    const bare: SystemNode = { id: 's', name: 's', kind: 'system', action: 'implement' }
    const implement = withContract(bare, contract)
    expect(implement).toEqual({ ...bare, contract })
    expect(withAction(implement, 'implement')).toEqual(implement)
    expect(withAction(implement, 'publish')).toEqual({ ...bare, action: 'publish' })
  })

  it('leaves out boundaries that say nothing', () => {
    const bare: SystemNode = { id: 's', name: 's', kind: 'system', action: 'implement' }
    const implement = withContract(bare, { scope: 'Only the parser' })
    expect(withContract(implement, { scope: ' ', constraints: [] })).toStrictEqual(bare)
  })

  it('finds what keeps a graph from running', () => {
    expect(quickIssues(graph)).toEqual([])
    const broken: Graph = {
      start: 'nope',
      nodes: [{ ...newNode('agent', 'a'), name: ' ' }],
      edges: [],
    }
    const messages = quickIssues(broken).map((i) => i.message)
    expect(messages).toContain('Name the step.')
    expect(messages).toContain('Choose the step the workflow starts at.')
    expect(messages).toContain('Add an end step.')
    expect(messages).toContain('Connect the step to the one that comes after it.')
  })
})

describe('conditions', () => {
  it('edits flat predicates as rows and back', () => {
    const one = { test: { path: 'a.passed', op: 'eq' as const, value: true } }
    expect(predicateRows(one)).toEqual({ mode: 'all', tests: [one.test] })
    const any = { any: [one, one] }
    expect(rowsPredicate(predicateRows(any)!)).toEqual(any)
    expect(rowsPredicate({ mode: 'all', tests: [] })).toBeNull()
    expect(predicateRows({ not: one })).toBeNull()
  })

  it('lists what conditions may read', () => {
    const g: Graph = {
      ...graph,
      nodes: [
        {
          ...(newNode('agent', 'a') as AgentNode),
          outputs: [{ name: 'ok', type: 'boolean', description: '', required: true, options: [] }],
        },
        { ...newNode('system', 'checks') },
        newNode('human', 'gate'),
        newNode('terminal', 'done'),
      ],
    }
    expect(conditionPaths(g)).toEqual([
      'a.outcome',
      'a.ok',
      'checks.outcome',
      'checks.passed',
      'gate.outcome',
      'gate.approved',
    ])
  })

  it('types the values it reads', () => {
    expect(parseValue('true', 'eq')).toBe(true)
    expect(parseValue('3', 'gt')).toBe(3)
    expect(parseValue('a, 2', 'in')).toEqual(['a', 2])
    expect(valueText(['a', 2])).toBe('a, 2')
  })

  it('shows "when …" for edges with a CEL expression', () => {
    expect(edgeLabel({ id: 'e', from: 'a', to: 'b', cel: 'a.x == true' })).toBe('when …')
    expect(edgeLabel({ id: 'e', from: 'a', to: 'b', cel: '' })).toBe('when …')
    expect(edgeLabel({ id: 'e', from: 'a', to: 'b', cel: 'a.x == true', label: 'custom' })).toBe(
      'custom',
    )
  })
})

describe('fallbackOf', () => {
  it('is the mapping without a label, else the built-in Default', () => {
    const bug = { label: 'bug', workflow_id: 'triage' }
    expect(fallbackOf([bug])).toBe('default')
    expect(fallbackOf([bug, { label: '', workflow_id: 'plan-first' }])).toBe('plan-first')
  })
})

describe('layout', () => {
  it('puts steps in columns by distance from the start', () => {
    const g: Graph = {
      start: 'a',
      nodes: ['a', 'b', 'c', 'd'].map((id) => ({ id, name: id, kind: 'fork' as const })),
      edges: [
        { id: '1', from: 'a', to: 'b' },
        { id: '2', from: 'a', to: 'c' },
        { id: '3', from: 'b', to: 'd' },
      ],
    }
    const at = layout(g)
    expect(at.get('a')).toEqual({ x: 0, y: 0 })
    expect(at.get('b')).toEqual({ x: 300, y: 0 })
    expect(at.get('c')).toEqual({ x: 300, y: 120 })
    expect(at.get('d')).toEqual({ x: 600, y: 0 })
  })
})

describe('shownItems', () => {
  it('names the promotion drafts and puts them in reading order', () => {
    const items = shownItems({
      prompt: 'Approve the upstream text',
      shown: {
        'prepare_upstream.pr_body': 'Fixes the login',
        'prepare_upstream.upstream_body': 'The login fails',
        'prepare_upstream.upstream_title': 'Login fails',
      },
    })
    expect(items.map((i) => [i.label, i.text])).toEqual([
      ['Upstream issue title', 'Login fails'],
      ['Upstream issue', 'The login fails'],
      ['Upstream pull request', 'Fixes the login'],
    ])
  })

  it('keeps other outputs by their path, as text', () => {
    const items = shownItems({ shown: { 'plan.risk': { level: 2 }, 'plan.note': null } })
    expect(items).toEqual([{ path: 'plan.risk', label: 'plan.risk', text: '{\n  "level": 2\n}' }])
  })

  it('shows nothing for a request without shown outputs', () => {
    expect(shownItems({ prompt: 'Approve?' })).toEqual([])
    expect(shownItems({ shown: ['x'] })).toEqual([])
  })
})
