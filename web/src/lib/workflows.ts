// Workflow graphs as the designer and the monitor draw them: conversion to
// and from React Flow, quick checks before the server's, and status tones.

import type { Edge, Node } from '@xyflow/react'
import type {
  EdgeOn,
  Graph,
  ImplementContract,
  Issue,
  Item,
  Mapping,
  NodeKind,
  Op,
  Predicate,
  RunStatus,
  StepRun,
  StepStatus,
  SystemAction,
  SystemNode,
  Test,
  WorkflowEdge,
  WorkflowNode,
} from './api/workflow-types'

/** The built-in workflow that runs an issue unless the project assigns another. */
export const DEFAULT_WORKFLOW = 'default'

/** What runs each item type unless the project assigns another. */
const BUILT_IN: Record<Item, string> = {
  issue: DEFAULT_WORKFLOW,
  pull_request: 'builtin_review',
  backport: 'builtin_backport',
  broken_build: 'builtin_fix_build',
}

export const ITEMS: readonly Item[] = ['issue', 'pull_request', 'backport', 'broken_build']

/** A project's assignment as the page edits it. */
export interface Assignment {
  /** The rows with a label, in the order they are tried in. */
  rows: Mapping[]
  /** What runs an item that no row takes. */
  any: Record<Item, string>
}

export function toAssignment(mappings: Mapping[]): Assignment {
  const any = (item: Item) =>
    mappings.find((m) => m.item === item && !m.label)?.workflow_id ?? BUILT_IN[item]
  return {
    rows: mappings.filter((m) => m.label),
    any: {
      issue: any('issue'),
      pull_request: any('pull_request'),
      backport: any('backport'),
      broken_build: any('broken_build'),
    },
  }
}

/** The rows to save, without what is built in anyway. */
export function fromAssignment({ rows, any }: Assignment): Mapping[] {
  return [
    ...rows.map((r) => ({ item: r.item, label: r.label.trim(), workflow_id: r.workflow_id })),
    ...ITEMS.filter((item) => any[item] !== BUILT_IN[item]).map((item) => ({
      item,
      label: '',
      workflow_id: any[item],
    })),
  ]
}

/** The rows with the one at `index` before or after its neighbour of the same item type. */
export function moveRow<T extends Mapping>(rows: T[], index: number, by: -1 | 1): T[] {
  const item = rows[index]?.item
  let other = index + by
  while (rows[other] && rows[other]?.item !== item) other += by
  const [a, b] = [rows[index], rows[other]]
  if (!a || !b) return rows
  return rows.map((r, i) => (i === index ? b : i === other ? a : r))
}

const ANY_TEXT: Record<Item, string> = {
  issue: 'any issue',
  pull_request: 'any pull request',
  backport: 'any backport',
  broken_build: 'any broken build',
}
const ITEM_TEXT: Record<Item, string> = {
  issue: 'issue',
  pull_request: 'PR',
  backport: 'backport',
  broken_build: 'build',
}

/** What a workflow runs in a project: `label: bug`, or `any issue` for the rest of a type. */
export function assignedTo(id: string, mappings: Mapping[]): { text: string; any: boolean }[] {
  const { rows, any } = toAssignment(mappings)
  return [
    ...ITEMS.filter((item) => any[item] === id).map((item) => ({
      text: ANY_TEXT[item],
      any: true,
    })),
    ...rows
      .filter((r) => r.workflow_id === id)
      .map((r) => ({ text: `${ITEM_TEXT[r.item]}: ${r.label}`, any: false })),
  ]
}

export type Tone = 'info' | 'primary' | 'warning' | 'success' | 'destructive' | 'muted' | 'neutral'

/** How a node shows in the monitor: its latest step's status. */
export type NodeState = StepStatus | 'idle'

export interface StepData extends Record<string, unknown> {
  node: WorkflowNode
  start: boolean
  issues: string[]
  state: NodeState
  /** Drawn in a run's monitor, with its state. */
  monitor: boolean
  /** The latest step of the node in a run, if any. */
  step?: StepRun
}

export interface EdgeData extends Record<string, unknown> {
  edge: WorkflowEdge
  issues: string[]
  taken: boolean
}

export type StepNode = Node<StepData, 'step'>
export type FlowEdge = Edge<EdgeData>

export const KIND_LABEL: Record<NodeKind, string> = {
  agent: 'Agent step',
  human: 'Human step',
  system: 'System step',
  plugin: 'Plugin step',
  condition: 'Condition',
  fork: 'Parallel split',
  join: 'Join',
  terminal: 'End',
}

export const SYSTEM_LABEL: Record<SystemAction, string> = {
  plan: 'Plan',
  implement: 'Implement issue',
  analyze: 'Analyze issue',
  run_checks: 'Run checks',
  self_review: 'Self review',
  publish: 'Publish pull request',
  await_review: 'Await review',
  address_review: 'Address review',
  post_analysis: 'Post analysis',
  review: 'Review pull request',
  post_review: 'Post review',
  cherry_pick: 'Cherry-pick pull request',
  retry_build: 'Retry build',
  report_build: 'Report build',
  await_guidance: 'Await message',
  promote: 'Promote upstream',
}

/** What a workflow that reviews pull requests may do. */
const REVIEW_ACTIONS: readonly SystemAction[] = ['review', 'post_review', 'await_review']

/** Whether the workflow reviews a pull request: it then does nothing else. */
const reviews = (graph: Graph) =>
  graph.nodes.some(
    (n) => n.kind === 'system' && (n.action === 'review' || n.action === 'post_review'),
  )

/** What a workflow that backports pull requests may do, besides its agent steps. */
const BACKPORT_ACTIONS: readonly SystemAction[] = [
  'cherry_pick',
  'run_checks',
  'self_review',
  'publish',
  'await_review',
  'address_review',
]

/** Whether the workflow puts a merged pull request on another branch. */
export const backports = (graph: Graph) =>
  graph.nodes.some((n) => n.kind === 'system' && n.action === 'cherry_pick')

const BUILD_ACTIONS: readonly SystemAction[] = ['retry_build', 'report_build']

/** Whether the workflow retries or reports a failed build. */
const onBuilds = (graph: Graph) =>
  graph.nodes.some((n) => n.kind === 'system' && BUILD_ACTIONS.includes(n.action))

/** What the workflow runs on, as the server tells it from its steps. */
export function itemOf(graph: Graph): Item {
  if (onBuilds(graph)) return 'broken_build'
  if (reviews(graph)) return 'pull_request'
  return backports(graph) ? 'backport' : 'issue'
}

const reviewKeepsTo = (n: WorkflowNode) =>
  n.kind === 'system' ? REVIEW_ACTIONS.includes(n.action) : n.kind !== 'agent'

export const EDGE_LABEL: Record<EdgeOn, string> = {
  completed: 'Completed',
  failed: 'Failed',
  blocked: 'Blocked',
  needs_input: 'Needs input',
  handover: 'Handover',
}

/** The outcomes a node's connections may follow, as the server allows. */
export function edgeKinds(kind: NodeKind): EdgeOn[] {
  switch (kind) {
    case 'agent':
      return ['completed', 'failed', 'blocked', 'needs_input', 'handover']
    case 'system':
    case 'plugin':
      return ['completed', 'failed', 'blocked']
    case 'human':
      return ['completed', 'failed']
    default:
      return ['completed']
  }
}

export const STEP_TONE: Record<NodeState, Tone> = {
  idle: 'muted',
  pending: 'neutral',
  running: 'info',
  waiting: 'warning',
  done: 'success',
  failed: 'destructive',
  cancelled: 'muted',
}

export const RUN_TONE: Record<RunStatus, Tone> = {
  running: 'info',
  suspended: 'warning',
  succeeded: 'success',
  failed: 'destructive',
  cancelled: 'muted',
}

export const RUN_LABEL: Record<RunStatus, string> = {
  running: 'Running',
  suspended: 'Waiting for you',
  succeeded: 'Succeeded',
  failed: 'Failed',
  cancelled: 'Cancelled',
}

export const STEP_LABEL: Record<NodeState, string> = {
  idle: 'Not reached',
  pending: 'Queued',
  running: 'Running',
  waiting: 'Waiting',
  done: 'Done',
  failed: 'Failed',
  cancelled: 'Skipped',
}

export const isActiveRun = (status: RunStatus) => status === 'running' || status === 'suspended'

/** Each node's latest step: the highest visit, then the highest attempt. */
export function latestSteps(steps: StepRun[]): Map<string, StepRun> {
  const latest = new Map<string, StepRun>()
  for (const s of steps) {
    const seen = latest.get(s.node)
    if (
      !seen ||
      s.visit > seen.visit ||
      (s.visit === seen.visit && s.attempt > seen.attempt) ||
      (s.visit === seen.visit && s.attempt === seen.attempt && s.id > seen.id)
    ) {
      latest.set(s.node, s)
    }
  }
  return latest
}

/** Issues by node and by edge id. */
export function issuesBy(issues: Issue[]) {
  const nodes = new Map<string, string[]>()
  const edges = new Map<string, string[]>()
  const graph: string[] = []
  for (const i of issues) {
    const into = i.node ? nodes : i.edge ? edges : null
    const key = i.node ?? i.edge
    if (into && key) into.set(key, [...(into.get(key) ?? []), i.message])
    else graph.push(i.message)
  }
  return { nodes, edges, graph }
}

const COLUMN = 300
const ROW = 120

/**
 * Where to draw nodes that have no position: columns by their distance
 * from the start, rows in the order they are met.
 */
export function layout(graph: Graph): Map<string, { x: number; y: number }> {
  const depth = new Map<string, number>([[graph.start, 0]])
  const queue = [graph.start]
  while (queue.length) {
    const id = queue.shift()!
    for (const e of graph.edges) {
      if (e.from === id && !depth.has(e.to)) {
        depth.set(e.to, (depth.get(id) ?? 0) + 1)
        queue.push(e.to)
      }
    }
  }
  const last = Math.max(0, ...depth.values())
  const rows = new Map<number, number>()
  const at = new Map<string, { x: number; y: number }>()
  for (const n of graph.nodes) {
    const column = depth.get(n.id) ?? last + 1
    const row = rows.get(column) ?? 0
    rows.set(column, row + 1)
    at.set(n.id, { x: column * COLUMN, y: row * ROW })
  }
  return at
}

/** A graph as React Flow nodes and edges. */
export function toFlow(
  graph: Graph,
  issues: Issue[] = [],
  steps?: StepRun[],
): { nodes: StepNode[]; edges: FlowEdge[] } {
  const by = issuesBy(issues)
  const latest = latestSteps(steps ?? [])
  // An edge was taken when a later step of its target followed its source.
  const taken = new Set<string>()
  for (const e of graph.edges) {
    const from = latest.get(e.from)
    const to = latest.get(e.to)
    if (
      from?.status === 'done' &&
      to &&
      (from.outcome?.kind ?? 'completed') === (e.on ?? 'completed')
    ) {
      taken.add(e.id)
    }
  }
  const placed = graph.nodes.every((n) => n.position) ? null : layout(graph)
  const nodes = graph.nodes.map((node): StepNode => {
    const step = latest.get(node.id)
    return {
      id: node.id,
      type: 'step',
      position: placed?.get(node.id) ?? node.position ?? { x: 0, y: 0 },
      data: {
        node,
        start: graph.start === node.id,
        issues: by.nodes.get(node.id) ?? [],
        state: step?.status ?? 'idle',
        monitor: steps !== undefined,
        step,
      },
    }
  })
  const edges = graph.edges.map((edge): FlowEdge => ({
    id: edge.id,
    source: edge.from,
    target: edge.to,
    label: edgeLabel(edge),
    animated: taken.has(edge.id) && latest.get(edge.to)?.status === 'running',
    data: { edge, issues: by.edges.get(edge.id) ?? [], taken: taken.has(edge.id) },
  }))
  return { nodes, edges }
}

/** What an edge says on the canvas. */
export function edgeLabel(edge: WorkflowEdge): string | undefined {
  if (edge.label) return edge.label
  const on = edge.on ?? 'completed'
  if (edge.when || edge.cel != null) return 'when …'
  return on === 'completed' ? undefined : EDGE_LABEL[on]
}

/** React Flow's nodes and edges back as a graph. */
export function fromFlow(nodes: StepNode[], edges: FlowEdge[], start: string): Graph {
  return {
    start,
    nodes: nodes.map((n) => ({
      ...n.data.node,
      position: { x: Math.round(n.position.x), y: Math.round(n.position.y) },
    })),
    edges: edges.map((e) => ({ ...e.data!.edge, from: e.source, to: e.target })),
  }
}

/** An id not yet taken, from a base like `agent`. */
export function freshId(base: string, taken: Iterable<string>): string {
  const used = new Set(taken)
  const clean = base.replace(/[^A-Za-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '') || 'step'
  if (!used.has(clean)) return clean
  for (let i = 2; ; i++) if (!used.has(`${clean}-${i}`)) return `${clean}-${i}`
}

/** A new node of a kind, with what it needs filled in. */
export function newNode(
  kind: Exclude<NodeKind, 'plugin'>,
  id: string,
  position = { x: 0, y: 0 },
): WorkflowNode {
  const base = { id, name: KIND_LABEL[kind], description: '', position }
  switch (kind) {
    case 'agent':
      return {
        ...base,
        kind,
        agent: '',
        contract: { objective: '' },
        outputs: [],
        session: 'continue',
        max_attempts: 1,
      }
    case 'human':
      return { ...base, kind, request: 'approval', prompt: '', fields: [] }
    case 'system':
      return { ...base, kind, action: 'run_checks', name: SYSTEM_LABEL.run_checks }
    case 'join':
      return { ...base, kind, policy: 'all' }
    case 'terminal':
      return { ...base, kind, result: 'success' }
    default:
      return { ...base, kind } as WorkflowNode
  }
}

/** An implement step with other boundaries: none at all when every field is blank. */
export function withContract(node: SystemNode, contract: ImplementContract): SystemNode {
  const { contract: _, ...rest } = node
  const texts = [
    contract.scope ?? '',
    ...(contract.constraints ?? []),
    ...(contract.criteria ?? []),
  ]
  return texts.some((t) => t.trim()) ? { ...rest, contract } : rest
}

/**
 * A system step with another action. Only an implement step has boundaries of
 * its own, only a review step a reviewer, and only a report build step labels.
 */
export function withAction(node: SystemNode, action: SystemAction): SystemNode {
  const { contract, agent, labels, ...rest } = node
  if (action === 'report_build' && labels) return { ...rest, action, labels }
  if (action === 'implement' && contract) return { ...rest, action, contract }
  return action === 'review' && agent ? { ...rest, action, agent } : { ...rest, action }
}

/** The outcome a new connection from a node follows: the first one free. */
export function nextEdgeOn(node: WorkflowNode, graph: Pick<Graph, 'edges'>): EdgeOn {
  const used = new Set(
    graph.edges.filter((e) => e.from === node.id).map((e) => e.on ?? 'completed'),
  )
  const kinds = edgeKinds(node.kind)
  if (node.kind === 'condition' || node.kind === 'fork') return 'completed'
  return kinds.find((k) => !used.has(k)) ?? 'completed'
}

const ID = /^[A-Za-z0-9_-]{1,64}$/

/**
 * Checks the designer runs as you edit, before the server's full ones:
 * ids, names, the start, ends and what each kind connects to.
 */
export function quickIssues(graph: Graph): Issue[] {
  const issues: Issue[] = []
  const node = (id: string, message: string) => issues.push({ node: id, edge: null, message })
  if (graph.nodes.length === 0)
    return [{ node: null, edge: null, message: 'The workflow has no steps.' }]
  const seen = new Set<string>()
  const reviewing = reviews(graph)
  const backporting = backports(graph)
  const building = onBuilds(graph)
  for (const n of graph.nodes) {
    if (reviewing && !reviewKeepsTo(n))
      node(n.id, 'A workflow that reviews pull requests cannot have this step.')
    if (backporting && n.kind === 'system' && !BACKPORT_ACTIONS.includes(n.action))
      node(n.id, 'A workflow that backports pull requests cannot have this step.')
    if (building && n.kind === 'system' && (n.action === 'analyze' || n.action === 'post_analysis'))
      node(n.id, 'A workflow for failed builds cannot have this step.')
    if (!ID.test(n.id)) node(n.id, 'A step id uses letters, digits, - and _.')
    else if (seen.has(n.id)) node(n.id, `Two steps have the id ${n.id}.`)
    seen.add(n.id)
    if (!n.name.trim()) node(n.id, 'Name the step.')
    if (n.kind === 'agent' && !n.contract?.objective?.trim())
      node(n.id, 'Say what the agent must achieve: the objective.')
    if (n.kind === 'human' && !n.prompt?.trim()) node(n.id, 'Say what the person is asked.')
  }
  if (!seen.has(graph.start)) {
    issues.push({ node: null, edge: null, message: 'Choose the step the workflow starts at.' })
  }
  if (!graph.nodes.some((n) => n.kind === 'terminal')) {
    issues.push({ node: null, edge: null, message: 'Add an end step.' })
  }
  for (const n of graph.nodes) {
    const out = graph.edges.filter((e) => e.from === n.id)
    const completed = out.filter((e) => (e.on ?? 'completed') === 'completed').length
    if (n.kind === 'terminal' && out.length > 0) node(n.id, 'An end step has no way out.')
    if (n.kind === 'fork' && completed < 2)
      node(n.id, 'A parallel split starts two branches or more.')
    if (n.kind === 'condition' && completed === 0) node(n.id, 'A condition needs its branches.')
    if (['agent', 'human', 'system', 'plugin', 'join'].includes(n.kind) && completed !== 1) {
      node(n.id, 'Connect the step to the one that comes after it.')
    }
  }
  return issues
}

/** A condition as the editor shows it: tests joined by all or any. */
export interface TestRows {
  mode: 'all' | 'any'
  tests: Test[]
}

/** The rows of a predicate, or null when it nests deeper than the editor shows. */
export function predicateRows(when: Predicate | null | undefined): TestRows | null {
  if (!when) return { mode: 'all', tests: [] }
  if ('test' in when) return { mode: 'all', tests: [when.test] }
  if ('all' in when || 'any' in when) {
    const mode = 'all' in when ? 'all' : 'any'
    const list = 'all' in when ? when.all : when.any
    const tests = list.map((p) => ('test' in p ? p.test : null))
    return tests.every((t) => t !== null) ? { mode, tests: tests as Test[] } : null
  }
  return null
}

/** Rows back as a predicate; no tests is no condition: the default branch. */
export function rowsPredicate({ mode, tests }: TestRows): Predicate | null {
  if (tests.length === 0) return null
  const [first] = tests
  if (tests.length === 1 && first) return { test: first }
  return mode === 'all'
    ? { all: tests.map((test) => ({ test })) }
    : { any: tests.map((test) => ({ test })) }
}

/** What a condition may read: each step's outcome and declared outputs. */
export function conditionPaths(graph: Pick<Graph, 'nodes'>): string[] {
  const paths: string[] = []
  for (const n of graph.nodes) {
    if (['condition', 'fork', 'join', 'terminal'].includes(n.kind)) continue
    paths.push(`${n.id}.outcome`)
    if (n.kind === 'agent' || n.kind === 'plugin')
      paths.push(...(n.outputs ?? []).map((f) => `${n.id}.${f.name}`))
    if (n.kind === 'human') {
      if (n.request === 'input') paths.push(...(n.fields ?? []).map((f) => `${n.id}.${f.name}`))
      else paths.push(`${n.id}.approved`)
    }
    if (n.kind === 'system' && n.action === 'run_checks') paths.push(`${n.id}.passed`)
    if (n.kind === 'system' && (n.action === 'await_review' || n.action === 'await_guidance'))
      paths.push(`${n.id}.result`)
    if (n.kind === 'system' && n.action === 'cherry_pick') paths.push(`${n.id}.result`)
    if (n.kind === 'system' && n.action === 'post_review')
      paths.push(`${n.id}.verdict`, `${n.id}.round`, `${n.id}.more`)
    if (n.kind === 'system' && n.action === 'retry_build') paths.push(`${n.id}.passed`)
    if (n.kind === 'system' && n.action === 'report_build') paths.push(`${n.id}.issue`)
    if (n.kind === 'system' && n.action === 'promote') paths.push(`${n.id}.pull_request`)
  }
  return paths
}

/** A typed value from what the editor's box says. */
export function parseValue(text: string, op: Op): unknown {
  if (op === 'in') return text.split(',').map((t) => parseValue(t.trim(), 'eq'))
  const t = text.trim()
  if (t === 'true' || t === 'false') return t === 'true'
  if (t !== '' && !Number.isNaN(Number(t))) return Number(t)
  return t
}

export function valueText(value: unknown): string {
  if (Array.isArray(value)) return value.map(valueText).join(', ')
  if (value === null || value === undefined) return ''
  return String(value)
}

/** An address the designer is at or goes to. */
interface Place {
  pathname: string
  search: object
}

/** The workflow version an address asks for. */
const askedVersion = ({ search }: Place) => ('v' in search ? search.v : undefined)

/**
 * Whether going from one address to the other drops the graph being edited:
 * another page or another version does, opening or closing a step does not.
 */
export function leavesGraph(current: Place, next: Place): boolean {
  return current.pathname !== next.pathname || askedVersion(current) !== askedVersion(next)
}

/** One earlier output an approval shows, read-only. */
export interface ShownItem {
  path: string
  label: string
  text: string
}

/** How the Contributor workflow's drafts read, in the order a reviewer reads them. */
const SHOWN_LABEL: [field: string, label: string][] = [
  ['upstream_title', 'Upstream issue title'],
  ['upstream_body', 'Upstream issue'],
  ['pr_body', 'Upstream pull request'],
]

/** The output of a `node.output` path. */
const outputOf = (path: string) => path.slice(path.indexOf('.') + 1)

/** Where a shown output comes in the reading order: the known drafts first. */
function shownRank(path: string): number {
  const at = SHOWN_LABEL.findIndex(([f]) => f === outputOf(path))
  return at === -1 ? SHOWN_LABEL.length : at
}

/**
 * The `shown` outputs of a request (`HumanStep.show`), as text: the known
 * drafts first and named, the rest by their `node.output` path. A value that
 * is not text reads as JSON.
 */
export function shownItems(request: Record<string, unknown>): ShownItem[] {
  const shown = request.shown
  if (!shown || typeof shown !== 'object' || Array.isArray(shown)) return []
  return Object.entries(shown as Record<string, unknown>)
    .filter(([, value]) => value !== null && value !== undefined)
    .map(([path, value]) => ({
      path,
      label: SHOWN_LABEL.find(([f]) => f === outputOf(path))?.[1] ?? path,
      text: typeof value === 'string' ? value : JSON.stringify(value, null, 2),
    }))
    .toSorted((a, b) => shownRank(a.path) - shownRank(b.path))
}
