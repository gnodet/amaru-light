// The workflow API's shapes, as `workflow/src/` and `src/workflow/records.rs` serialize them.

import type { SlotPlace, TicketEvent } from './types'

export type NodeKind =
  'agent' | 'human' | 'system' | 'plugin' | 'condition' | 'fork' | 'join' | 'terminal'
export type EdgeOn = 'completed' | 'failed' | 'blocked' | 'needs_input' | 'handover'
export type FieldType = 'text' | 'number' | 'boolean' | 'choice'
export type SessionMode = 'continue' | 'fresh'
export type SystemAction =
  | 'plan'
  | 'implement'
  | 'analyze'
  | 'run_checks'
  | 'self_review'
  | 'publish'
  | 'await_review'
  | 'address_review'
  | 'post_analysis'
  | 'review'
  | 'post_review'
  | 'cherry_pick'
  | 'retry_build'
  | 'report_build'
  | 'await_guidance'
  | 'promote'
export type JoinPolicy = 'all' | 'any'
export type TerminalResult = 'success' | 'failure' | 'cancelled'
export type Op = 'eq' | 'ne' | 'gt' | 'lt' | 'in' | 'exists'

export interface Position {
  x: number
  y: number
}

/** A value an agent reports or a person fills in. */
export interface Field {
  name: string
  type: FieldType
  description: string
  required: boolean
  options: string[]
}

export interface Contract {
  objective: string
  scope: string
  context: string
  constraints: string[]
  artifacts: string[]
  criteria: string[]
  stop: string[]
  handover: string[]
}

export type ImplementContract = Partial<Pick<Contract, 'scope' | 'constraints' | 'criteria'>>

export interface Test {
  path: string
  op: Op
  value?: unknown
}

export type Predicate =
  { all: Predicate[] } | { any: Predicate[] } | { not: Predicate } | { test: Test }

interface NodeBase {
  id: string
  name: string
  description?: string
  position?: Position
}

export interface AgentNode extends NodeBase {
  kind: 'agent'
  agent?: string
  contract?: Partial<Contract>
  outputs?: Field[]
  session?: SessionMode
  max_attempts?: number
  timeout_minutes?: number | null
  max_visits?: number | null
}

export interface HumanNode extends NodeBase {
  kind: 'human'
  request?: 'approval' | 'input'
  prompt?: string
  fields?: Field[]
  /** Earlier outputs shown to the person, read-only, as `node.output` paths. */
  show?: string[]
}

export interface SystemNode extends NodeBase {
  kind: 'system'
  action: SystemAction
  max_visits?: number | null
  /** An implement step's own boundaries, on top of the built-in prompt. */
  contract?: ImplementContract
  /** Who reviews in a review step; empty: the project's reviewers. */
  agent?: string
  /** What a report build step puts on its issue. */
  labels?: string[]
}

/** A step an installed plugin does, at one version. */
export interface PluginNode extends NodeBase {
  kind: 'plugin'
  plugin: string
  version: string
  digest: string
  /** The plugin's settings by name, as text. */
  config?: Record<string, string>
  outputs?: Field[]
  timeout_seconds?: number
  max_visits?: number | null
}

export interface ConditionNode extends NodeBase {
  kind: 'condition'
}

export interface ForkNode extends NodeBase {
  kind: 'fork'
}

export interface JoinNode extends NodeBase {
  kind: 'join'
  policy?: JoinPolicy
}

export interface TerminalNode extends NodeBase {
  kind: 'terminal'
  result?: TerminalResult
}

export type WorkflowNode =
  | AgentNode
  | HumanNode
  | SystemNode
  | PluginNode
  | ConditionNode
  | ForkNode
  | JoinNode
  | TerminalNode

export interface WorkflowEdge {
  id: string
  from: string
  to: string
  on?: EdgeOn
  when?: Predicate | null
  /** A CEL expression, alternative to `when`. At most one may be set. */
  cel?: string | null
  label?: string
}

export interface Graph {
  start: string
  nodes: WorkflowNode[]
  edges: WorkflowEdge[]
}

/** What keeps a graph from being published. */
export interface Issue {
  node: string | null
  edge: string | null
  message: string
}

export interface Workflow {
  id: string
  repo: string
  name: string
  description: string
  builtin: boolean
  archived: boolean
  published: number | null
  /** What a project may assign the published version: null for Adopt, or when none is published. */
  item: Item | null
  draft: number | null
  created_at: string
  updated_at: string
}

export interface WorkflowVersion {
  workflow_id: string
  version: number
  graph: Graph
  issues: Issue[]
  note: string
  created_at: string
  updated_at: string
  published_at: string | null
}

/** `GET /api/workflows/{id}`. */
export interface WorkflowDetail {
  workflow: Workflow
  versions: WorkflowVersion[]
  mappings: { repo: string; item: Item; label: string }[]
}

/**
 * What an assignment tells apart: issues, pull requests to review, merged ones
 * to backport, and failed builds.
 */
export type Item = 'issue' | 'pull_request' | 'backport' | 'broken_build'

/**
 * Which workflow runs a project's items of one type with a label; '' is any
 * other label. A failed build goes by the name of its GitHub Actions workflow.
 */
export interface Mapping {
  item: Item
  label: string
  workflow_id: string
}

export type RunStatus = 'running' | 'suspended' | 'succeeded' | 'failed' | 'cancelled'
export type StepStatus = 'pending' | 'running' | 'waiting' | 'done' | 'failed' | 'cancelled'
export type OutcomeKind =
  'completed' | 'needs_input' | 'blocked' | 'failed' | 'handover' | 'cancelled'

export interface Run {
  id: number
  ticket_id: number
  repo: string
  number: number
  /** What the ticket works on: `owner/name#42`, a Jira key, or a CI run. */
  reference: string
  title: string
  workflow_id: string
  workflow_name: string
  version: number
  status: RunStatus
  error: string | null
  started_at: string
  updated_at: string
  finished_at: string | null
  /** The node of its latest step. */
  current: string | null
  /** Whether a request of the run waits for a person. */
  waiting: boolean
  /** Its ticket's place in the queue for a worker slot, while the run goes on. */
  waits_for_slot: SlotPlace | null
}

export interface RunList {
  runs: Run[]
  total: number
}

export interface Outcome {
  kind: OutcomeKind
  summary: string
  outputs: Record<string, unknown>
  artifacts: { kind: string; path: string; description: string }[]
  assumptions: string[]
  files: string[]
  questions: { text: string; essential: boolean }[]
  handover: { to: string; reason: string; context: string } | null
  error: string | null
}

export interface StepRun {
  id: number
  run_id: number
  node: string
  visit: number
  attempt: number
  status: StepStatus
  outcome: Outcome | null
  from_step: number | null
  agent: string | null
  created_at: string
  started_at: string | null
  finished_at: string | null
}

export type InterventionKind = 'approval' | 'input' | 'question' | 'unblock'

export interface Intervention {
  id: number
  run_id: number
  step_id: number
  ticket_id: number
  repo: string
  number: number
  node: string
  kind: InterventionKind
  /** The prompt, the form fields or the questions. */
  request: Record<string, unknown>
  status: 'open' | 'answered' | 'cancelled'
  response: Record<string, unknown> | null
  responded_by: string | null
  created_at: string
  responded_at: string | null
}

/** `GET /api/runs/{id}`. */
export interface RunDetail {
  run: Run
  graph: Graph
  steps: StepRun[]
  interventions: Intervention[]
}

/** `GET /api/runs/{id}/steps/{step}`. */
export interface StepDetail {
  step: StepRun
  attempts: StepRun[]
  events: TicketEvent[]
  interventions: Intervention[]
}
