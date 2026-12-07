import { Handle, Position, type NodeProps } from '@xyflow/react'
import {
  Bot,
  CircleAlert,
  CircleStop,
  GitBranch,
  GitFork,
  GitMerge,
  Play,
  Server,
  UserCheck,
  type LucideIcon,
} from 'lucide-react'
import type { NodeKind, WorkflowNode } from '@/lib/api/workflow-types'
import { cn } from '@/lib/utils'
import { KIND_LABEL, SYSTEM_LABEL, type StepNode } from '@/lib/workflows'
import { StepStatusBadge } from './run-status'

export const KIND_ICON: Record<NodeKind, LucideIcon> = {
  agent: Bot,
  human: UserCheck,
  system: Server,
  condition: GitBranch,
  fork: GitFork,
  join: GitMerge,
  terminal: CircleStop,
}

/** The line under a node's name: what it runs or decides. */
export function nodeSummary(node: WorkflowNode): string {
  switch (node.kind) {
    case 'agent':
      return node.agent || 'Ticket agent'
    case 'human':
      return node.request === 'input' ? 'Form' : 'Approval'
    case 'system':
      return SYSTEM_LABEL[node.action]
    case 'join':
      return node.policy === 'any' ? 'First branch' : 'All branches'
    case 'terminal':
      return node.result === 'failure'
        ? 'Fails the run'
        : node.result === 'cancelled'
          ? 'Cancels the run'
          : 'Succeeds'
    default:
      return KIND_LABEL[node.kind]
  }
}

const STATE_RING: Record<string, string> = {
  running: 'border-info ring-2 ring-info/25',
  waiting: 'border-warning ring-2 ring-warning/25',
  done: 'border-success/60',
  failed: 'border-destructive ring-2 ring-destructive/20',
  cancelled: 'border-dashed opacity-60',
}

/** One step on the canvas: its kind, name, what it runs, and its state. */
export function StepNodeView({ data, selected }: NodeProps<StepNode>) {
  const { node, start, issues, state } = data
  const Icon = KIND_ICON[node.kind]
  const terminal = node.kind === 'terminal'
  const monitor = data.monitor
  return (
    <div
      className={cn(
        'flex w-56 flex-col gap-1.5 rounded-lg border border-border bg-card px-3 py-2.5 text-card-foreground shadow-sm transition-shadow',
        monitor && STATE_RING[state],
        issues.length > 0 && 'border-destructive',
        selected && 'ring-2 ring-primary/40',
      )}
      aria-label={`${KIND_LABEL[node.kind]} ${node.name}`}
    >
      <Handle type="target" position={Position.Left} />
      <div className="flex items-center gap-2">
        <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-secondary text-secondary-foreground">
          <Icon className="size-3.5" aria-hidden="true" />
        </span>
        <span className="min-w-0 flex-1 truncate text-control">{node.name || node.id}</span>
        {start ? (
          <Play className="size-3.5 shrink-0 text-primary" aria-label="Starts here" />
        ) : null}
        {issues.length > 0 ? (
          <CircleAlert
            className="size-3.5 shrink-0 text-destructive"
            aria-label={`${issues.length} problem${issues.length > 1 ? 's' : ''}`}
          />
        ) : null}
      </div>
      <div className="flex items-center justify-between gap-2">
        <span className="truncate font-mono text-label text-muted-foreground">
          {nodeSummary(node)}
        </span>
        {monitor ? <StepStatusBadge state={state} /> : null}
      </div>
      {terminal ? null : <Handle type="source" position={Position.Right} />}
    </div>
  )
}

export const nodeTypes = { step: StepNodeView }
