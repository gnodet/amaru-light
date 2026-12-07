import {
  CircleCheck,
  CircleDashed,
  CircleSlash,
  CircleX,
  Hand,
  LoaderCircle,
  type LucideIcon,
} from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import type { RunStatus } from '@/lib/api/workflow-types'
import { RUN_LABEL, RUN_TONE, STEP_LABEL, STEP_TONE, type NodeState } from '@/lib/workflows'

// A status always shows an icon with its color, never color alone.
const RUN_ICON: Record<RunStatus, LucideIcon> = {
  running: LoaderCircle,
  suspended: Hand,
  succeeded: CircleCheck,
  failed: CircleX,
  cancelled: CircleSlash,
}

export const STEP_ICON: Record<NodeState, LucideIcon> = {
  idle: CircleDashed,
  pending: CircleDashed,
  running: LoaderCircle,
  waiting: Hand,
  done: CircleCheck,
  failed: CircleX,
  cancelled: CircleSlash,
}

const spin = 'animate-spin [animation-duration:2.4s]'

export function RunStatusBadge({ status }: { status: RunStatus }) {
  const Icon = RUN_ICON[status]
  return (
    <Badge tone={RUN_TONE[status]}>
      <Icon aria-hidden="true" className={status === 'running' ? spin : undefined} />
      {RUN_LABEL[status]}
    </Badge>
  )
}

export function StepStatusBadge({ state }: { state: NodeState }) {
  const Icon = STEP_ICON[state]
  return (
    <Badge tone={STEP_TONE[state]}>
      <Icon aria-hidden="true" className={state === 'running' ? spin : undefined} />
      {STEP_LABEL[state]}
    </Badge>
  )
}
