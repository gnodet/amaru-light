import { CircleCheck, CircleSlash, Eye, Hand, LoaderCircle, type LucideIcon } from 'lucide-react'
import { useQuery } from '@tanstack/react-query'
import { Badge } from '@/components/ui/badge'
import { infoQuery } from '@/lib/api/queries'
import type { TicketState } from '@/lib/api/types'
import { groupOf, stateLabel, type Group } from '@/lib/tickets'

// A state always shows an icon with its color, so it never depends on
// color alone.
export const GROUP_STYLE: Record<
  Group,
  { tone: 'info' | 'primary' | 'warning' | 'success' | 'muted'; icon: LucideIcon; name: string }
> = {
  active: { tone: 'info', icon: LoaderCircle, name: 'In progress' },
  review: { tone: 'primary', icon: Eye, name: 'Awaiting review' },
  blocked: { tone: 'warning', icon: Hand, name: 'Needs you' },
  done: { tone: 'success', icon: CircleCheck, name: 'Finished' },
  cancelled: { tone: 'muted', icon: CircleSlash, name: 'Cancelled' },
}

/** A state's badge; `label` replaces the state's name, with the same tone
 * and icon (`badgeLabel`: "review in fork"). */
export function StateBadge({
  state,
  label,
  className,
}: {
  state: TicketState
  label?: string
  className?: string
}) {
  const { data: info } = useQuery({ ...infoQuery, refetchInterval: false })
  const group = groupOf(state, info?.states)
  const { tone, icon: Icon } = GROUP_STYLE[group]
  return (
    <Badge tone={tone} className={className}>
      <Icon
        aria-hidden="true"
        className={
          group === 'active' && state !== 'QUEUED' && state !== 'WAITING'
            ? 'animate-spin [animation-duration:2.4s]'
            : undefined
        }
      />
      {label ?? stateLabel(state)}
    </Badge>
  )
}
