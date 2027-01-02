import { describe, expect, it } from 'vitest'
import type {
  AgentNode,
  Graph,
  Item,
  Mapping,
  StepRun,
  SystemAction,
  SystemNode,
  WorkflowNode,
} from './api/workflow-types'
import {
  assignedTo,
  conditionPaths,
  edgeLabel,
  freshId,
  fromAssignment,
  fromFlow,
  issuesBy,
  itemOf,
  layout,
  latestSteps,
  leavesGraph,
  moveRow,
  newNode,
  nextEdgeOn,
  parseValue,
  predicateRows,
  quickIssues,
  rowsPredicate,
  toAssignment,
  shownItems,
  toFlow,
  valueText,
  withAction,
  withContract,
} from './workflows'

const system = (id: string, action: SystemAction): SystemNode => ({
  id,
  name: id,
  kind: 'system',
  action,
})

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
        { ...(newNode('system', 'wait') as SystemNode), action: 'await_guidance' },
        newNode('human', 'gate'),
        newNode('terminal', 'done'),
      ],
    }
    expect(conditionPaths(g)).toEqual([
      'a.outcome',
      'a.ok',
      'checks.outcome',
      'checks.passed',
      'wait.outcome',
      'wait.result',
      'gate.outcome',
      'gate.approved',
    ])
  })

  it('reads the outputs of a plugin step, and checks its connections', () => {
    const say: WorkflowNode = {
      id: 'say',
      name: 'say',
      kind: 'plugin',
      plugin: 'say',
      version: '1.0.0',
      digest: 'sha256:1',
      outputs: [{ name: 'id', type: 'text', description: '', required: true, options: [] }],
    }
    expect(conditionPaths({ nodes: [say] })).toEqual(['say.outcome', 'say.id'])
    const alone = quickIssues({ start: 'say', nodes: [say], edges: [] })
    expect(alone.some((i) => i.node === 'say')).toBe(true)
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

describe('the assignment', () => {
  const row = (item: Item, label: string, workflow_id: string): Mapping => ({
    item,
    label,
    workflow_id,
  })
  const bug = row('issue', 'bug', 'triage')
  const docs = row('issue', 'docs', 'write')
  const security = row('pull_request', 'security', 'audit')

  it('runs the built-in workflows where the project has no row', () => {
    expect(toAssignment([bug])).toEqual({
      rows: [bug],
      any: {
        issue: 'default',
        pull_request: 'builtin_review',
        backport: 'builtin_backport',
        broken_build: 'builtin_fix_build',
      },
    })
    expect(toAssignment([row('pull_request', '', 'audit')]).any).toEqual({
      issue: 'default',
      pull_request: 'audit',
      backport: 'builtin_backport',
      broken_build: 'builtin_fix_build',
    })
  })

  it('saves what differs from the built-in', () => {
    const rows = [{ ...bug, label: ' bug ' }]
    const any = {
      issue: 'default',
      pull_request: 'audit',
      backport: 'builtin_backport',
      broken_build: 'builtin_fix_build',
    }
    expect(fromAssignment({ rows, any })).toEqual([bug, row('pull_request', '', 'audit')])
  })

  it('names a broken build by its GitHub Actions workflow', () => {
    const nightly = row('broken_build', 'Nightly', 'report')
    expect(assignedTo('report', [nightly])).toEqual([{ text: 'build: Nightly', any: false }])
    expect(assignedTo('builtin_fix_build', [nightly])).toEqual([
      { text: 'any broken build', any: true },
    ])
  })

  it('moves a row past its neighbour of the same item type', () => {
    const rows = [bug, security, docs]
    expect(moveRow(rows, 0, 1)).toEqual([docs, security, bug])
    expect(moveRow(rows, 2, -1)).toEqual([docs, security, bug])
    expect(moveRow(rows, 1, 1)).toEqual(rows)
  })

  it('knows what a workflow runs on from its steps', () => {
    const graph = (...nodes: WorkflowNode[]): Graph => ({ start: 'a', nodes, edges: [] })
    const pick = system('pick', 'cherry_pick')
    expect(itemOf(graph(pick, system('checks', 'run_checks')))).toBe('backport')
    expect(itemOf(graph(system('post', 'post_review')))).toBe('pull_request')
    expect(itemOf(graph(system('checks', 'run_checks')))).toBe('issue')
    expect(conditionPaths(graph(pick))).toContain('pick.result')
    const wrong = quickIssues(graph(pick, system('do', 'implement')))
    const message = 'A workflow that backports pull requests cannot have this step.'
    expect(wrong.filter((i) => i.message === message).map((i) => i.node)).toEqual(['do'])
  })

  it('says what a workflow runs', () => {
    const mappings = [bug, security]
    expect(assignedTo('default', mappings)).toEqual([{ text: 'any issue', any: true }])
    expect(assignedTo('audit', mappings)).toEqual([{ text: 'PR: security', any: false }])
    expect(assignedTo('write', mappings)).toEqual([])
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

describe('a workflow that reviews pull requests', () => {
  const flow = (...nodes: WorkflowNode[]): Graph => ({
    start: nodes[0]!.id,
    nodes: [...nodes, newNode('terminal', 'done')],
    edges: nodes.map((n, i) => ({ id: n.id, from: n.id, to: nodes[i + 1]?.id ?? 'done' })),
  })

  it('has no step that changes code', () => {
    const review = system('review', 'review')
    const post = system('post', 'post_review')
    const gate: WorkflowNode = { id: 'gate', name: 'gate', kind: 'human', prompt: 'Post it?' }
    expect(quickIssues(flow(review, gate, post))).toEqual([])
    expect(quickIssues(flow(review, system('publish', 'publish'), post))).toEqual([
      {
        node: 'publish',
        edge: null,
        message: 'A workflow that reviews pull requests cannot have this step.',
      },
    ])
  })

  it('tells a workflow for failed builds by its steps', () => {
    const retry = system('retry', 'retry_build')
    expect(itemOf(flow(retry, system('fix', 'implement')))).toBe('broken_build')
    expect(itemOf(flow(system('look', 'review')))).toBe('pull_request')
    expect(itemOf(flow(system('fix', 'implement')))).toBe('issue')
    expect(quickIssues(flow(retry, system('look', 'analyze')))).toEqual([
      {
        node: 'look',
        edge: null,
        message: 'A workflow for failed builds cannot have this step.',
      },
    ])
  })

  it('keeps labels with a report build step alone', () => {
    const report = { ...system('report', 'report_build'), labels: ['ci'] }
    expect(withAction(report, 'report_build')).toEqual(report)
    expect(withAction(report, 'publish')).toStrictEqual(system('report', 'publish'))
  })

  it('keeps the reviewer with a review step alone', () => {
    const review = { ...system('review', 'review'), agent: 'claude' }
    expect(withAction(review, 'review')).toEqual(review)
    expect(withAction(review, 'run_checks')).toStrictEqual(system('review', 'run_checks'))
  })
})

describe('leaving the designer', () => {
  const at = (search: object, pathname = '/projects/acme/widgets/workflows/ship') => ({
    pathname,
    search,
  })

  it('keeps the graph when a step opens or closes', () => {
    expect(leavesGraph(at({}), at({ node: 'plan' }))).toBe(false)
    expect(leavesGraph(at({ v: 3, node: 'plan' }), at({ v: 3 }))).toBe(false)
  })

  it('drops the graph for another version or page', () => {
    expect(leavesGraph(at({ v: 3 }), at({ v: 4 }))).toBe(true)
    expect(leavesGraph(at({ node: 'plan' }), at({ v: 3 }))).toBe(true)
    expect(leavesGraph(at({}), at({}, '/agents'))).toBe(true)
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
