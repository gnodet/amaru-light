import { Hand, Search, Users, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import type { Info } from '@/lib/api/types'
import { DECISION, type TicketFilters } from '@/lib/tickets'
import { cn } from '@/lib/utils'
import { StateFacet } from './state-facet'

const ALL = '__all'

/** The filters, apart from the page and the order. */
export const FILTER_KEYS = [
  'q',
  'group',
  'state',
  'decision',
  'repo',
  'agent',
  'origin',
  'goal',
  'kind',
  'waiting_on',
] as const

function FacetSelect({
  label,
  value,
  options,
  onChange,
  className,
}: {
  label: string
  value: string | undefined
  options: { value: string; label: string }[]
  onChange: (value: string | undefined) => void
  className?: string
}) {
  return (
    <Select value={value ?? ALL} onValueChange={(v) => onChange(v === ALL ? undefined : v)}>
      <SelectTrigger
        aria-label={label}
        className={cn('w-auto min-w-36', value && 'border-primary', className)}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL}>{`Any ${label.toLowerCase()}`}</SelectItem>
        {options.map((o) => (
          <SelectItem key={o.value} value={o.value}>
            {o.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/** Search text and facets; every change goes into the page's address. */
export function TicketFilterBar({
  filters,
  info,
  infoFailed = false,
  onChange,
  fixedRepo = false,
  fixedGoal = false,
  waiting = 0,
  waitingOthers = 0,
}: {
  filters: TicketFilters
  info: Info | undefined
  /** `/api/info` could not be loaded: the single states cannot be offered. */
  infoFailed?: boolean
  onChange: (next: TicketFilters) => void
  /** The list belongs to one project: no project filter. */
  fixedRepo?: boolean
  /** The list belongs to discussions only: no goal filter. */
  fixedGoal?: boolean
  /** How many tickets wait for you: the filter shows while any do or it is on. */
  waiting?: number
  /** How many tickets await others' review: shown under the same rule. */
  waitingOthers?: number
}) {
  const set = <K extends keyof TicketFilters>(key: K, value: TicketFilters[K]) =>
    onChange({ ...filters, [key]: value || undefined })
  const active = FILTER_KEYS.some(
    (k) => filters[k] && !(fixedRepo && k === 'repo') && !(fixedGoal && k === 'kind'),
  )
  const repos = info?.projects.map((p) => p.repo) ?? []
  const agents = info?.agent_options.map((o) => o.key) ?? info?.agent_names ?? []

  return (
    <div className="flex flex-col gap-2 border-b border-border p-3 sm:flex-row sm:flex-wrap sm:items-center">
      <div className="relative min-w-0 flex-1 sm:min-w-72 sm:shrink-0">
        <Search
          className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
          aria-hidden="true"
        />
        <Input
          type="search"
          aria-label="Search tickets"
          placeholder="Search id, issue, title, branch…"
          className="pl-9"
          value={filters.q ?? ''}
          onChange={(e) => set('q', e.target.value)}
        />
      </div>
      <div className="flex flex-wrap gap-2">
        {/* The two are exclusive: pressing one releases the other. */}
        {waiting || filters.waiting_on === 'you' ? (
          <Button
            variant={filters.waiting_on === 'you' ? 'primary' : 'outline'}
            aria-pressed={filters.waiting_on === 'you'}
            onClick={() => set('waiting_on', filters.waiting_on === 'you' ? undefined : 'you')}
          >
            <Hand />
            Waiting for you{waiting ? ` · ${waiting}` : ''}
          </Button>
        ) : null}
        {waitingOthers || filters.waiting_on === 'others' ? (
          <Button
            variant={filters.waiting_on === 'others' ? 'primary' : 'outline'}
            aria-pressed={filters.waiting_on === 'others'}
            onClick={() =>
              set('waiting_on', filters.waiting_on === 'others' ? undefined : 'others')
            }
          >
            <Users />
            Waiting for others{waitingOthers ? ` · ${waitingOthers}` : ''}
          </Button>
        ) : null}
        <StateFacet
          group={filters.group}
          state={filters.state}
          states={info?.states}
          failed={infoFailed}
          onChange={(next) => onChange({ ...filters, ...next })}
        />
        <FacetSelect
          label="Review decision"
          value={filters.decision}
          onChange={(v) => set('decision', v as TicketFilters['decision'])}
          options={Object.entries(DECISION).map(([value, label]) => ({ value, label }))}
        />
        {repos.length > 1 && !fixedRepo ? (
          <FacetSelect
            label="Project"
            value={filters.repo}
            onChange={(v) => set('repo', v)}
            options={repos.map((r) => ({ value: r, label: r }))}
          />
        ) : null}
        {agents.length > 1 ? (
          <FacetSelect
            label="Agent"
            value={filters.agent}
            onChange={(v) => set('agent', v)}
            options={agents.map((a) => ({ value: a, label: a }))}
          />
        ) : null}
        <FacetSelect
          label="Origin"
          value={filters.origin}
          onChange={(v) => set('origin', v as TicketFilters['origin'])}
          options={[
            { value: 'manual', label: 'Claimed by hand' },
            { value: 'milestone', label: 'From a milestone' },
            { value: 'autonomous', label: 'Picked up by label' },
          ]}
        />
        {!fixedGoal ? (
          <FacetSelect
            label="Goal"
            value={filters.goal}
            onChange={(v) => set('goal', v as TicketFilters['goal'])}
            options={[
              { value: 'implement', label: 'Implement' },
              { value: 'analyze', label: 'Analyze' },
              { value: 'review', label: 'Review' },
              { value: 'backport', label: 'Backport' },
            ]}
          />
        ) : null}
        {active ? (
          <Button
            variant="ghost"
            onClick={() =>
              onChange({
                repo: fixedRepo ? filters.repo : undefined,
                kind: fixedGoal ? filters.kind : undefined,
                per_page: filters.per_page,
                sort: filters.sort,
                dir: filters.dir,
              })
            }
          >
            <X />
            Clear
          </Button>
        ) : null}
      </div>
    </div>
  )
}
