import {
  CircleCheck,
  CircleSlash,
  Eye,
  Hand,
  Hourglass,
  LoaderCircle,
  type LucideIcon,
} from 'lucide-react'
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

/** A ticket's state. `waits`: its next step has to wait (`isHeld`), so the
 *  badge does not look busy. `label` replaces the state's name, with the same
 *  tone and icon (`badgeLabel`: "review in fork"). */
export function StateBadge({
  state,
  waits = false,
  label,
  className,
}: {
  state: TicketState
  waits?: boolean
  label?: string
  className?: string
}) {
  const { data: info } = useQuery(infoQuery)
  const group = groupOf(state, info?.states)
  const { tone, icon: Icon } = waits
    ? { tone: 'muted' as const, icon: Hourglass }
    : GROUP_STYLE[group]
  return (
    <Badge tone={tone} className={className}>
      <Icon
        aria-hidden="true"
        className={
          group === 'active' && !waits && state !== 'QUEUED' && state !== 'WAITING'
            ? 'animate-spin [animation-duration:2.4s]'
            : undefined
        }
      />
      {label ?? stateLabel(state)}
      {waits ? <span className="sr-only">, waiting</span> : null}
    </Badge>
  )
}
