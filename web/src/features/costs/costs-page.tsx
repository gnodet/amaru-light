import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { type ReactNode, useState } from 'react'
import { Card } from '@/components/ui/card'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { EmptyState, ErrorState, PageHeader } from '@/components/app/page'
import { costsOverviewQuery, infoQuery } from '@/lib/api/queries'
import type { CostSummary } from '@/lib/api/types'
import { profileLabel, projectOptions } from '@/lib/costs'
import { duration, tokens, usd } from '@/lib/format'
import { DollarSign } from 'lucide-react'

type Period = 'day' | 'week' | 'month' | 'all'

const PERIODS: { value: Period; label: string }[] = [
  { value: 'day', label: 'Last 24 hours' },
  { value: 'week', label: 'Last 7 days' },
  { value: 'month', label: 'Last 30 days' },
  { value: 'all', label: 'All time' },
]

function Tile({ value, label }: { value: string; label: string }) {
  return (
    <Card className="flex flex-col gap-1 p-4">
      <span className="text-heading tabular-nums">{value}</span>
      <span className="text-label text-muted-foreground">{label}</span>
    </Card>
  )
}

function PeriodSelect({ value, onChange }: { value: Period; onChange: (p: Period) => void }) {
  return (
    <div className="flex gap-1 rounded-lg border border-border bg-muted p-0.5">
      {PERIODS.map((p) => (
        <button
          key={p.value}
          onClick={() => onChange(p.value)}
          className={`rounded-md px-3 py-1 text-label transition-colors ${
            value === p.value
              ? 'bg-background text-foreground shadow-sm'
              : 'text-muted-foreground hover:text-foreground'
          }`}
        >
          {p.label}
        </button>
      ))}
    </div>
  )
}

const ALL = '__all'

function ProjectSelect({
  value,
  onChange,
}: {
  value: string | undefined
  onChange: (project: string | undefined) => void
}) {
  const info = useQuery(infoQuery).data
  const repos = projectOptions(info, value)
  return (
    <Select value={value ?? ALL} onValueChange={(v) => onChange(v === ALL ? undefined : v)}>
      <SelectTrigger aria-label="Project" className="w-auto min-w-44">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL}>All projects</SelectItem>
        {repos.map((repo) => (
          <SelectItem key={repo} value={repo}>
            {repo}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/** One breakdown of the costs: a row per key, the costliest first. */
function BreakdownTable<T extends CostSummary>({
  id,
  title,
  keyHeader,
  rows,
  rowKey,
  renderKey,
}: {
  id: string
  title: string
  keyHeader: string
  rows: T[]
  rowKey: (row: T) => string
  renderKey: (row: T) => ReactNode
}) {
  return (
    <section aria-labelledby={id} className="flex flex-col gap-3">
      <h2 id={id} className="text-subheading">
        {title}
      </h2>
      <Card className="overflow-hidden">
        <Table>
          <TableHeader>
            <TableRow className="hover:bg-transparent">
              <TableHead>{keyHeader}</TableHead>
              <TableHead className="text-right">Cost</TableHead>
              <TableHead className="text-right">Sessions</TableHead>
              <TableHead className="hidden text-right md:table-cell">Input tokens</TableHead>
              <TableHead className="hidden text-right md:table-cell">Output tokens</TableHead>
              <TableHead className="hidden text-right lg:table-cell">Duration</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map((row) => (
              <TableRow key={rowKey(row)} className="relative">
                <TableCell>{renderKey(row)}</TableCell>
                <TableCell className="text-right tabular-nums">{usd(row.total_cost_usd)}</TableCell>
                <TableCell className="text-right tabular-nums">{row.session_count}</TableCell>
                <TableCell className="hidden text-right tabular-nums md:table-cell">
                  {tokens(row.total_input_tokens)}
                </TableCell>
                <TableCell className="hidden text-right tabular-nums md:table-cell">
                  {tokens(row.total_output_tokens)}
                </TableCell>
                <TableCell className="hidden text-right tabular-nums lg:table-cell">
                  {duration(row.total_duration_secs)}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Card>
    </section>
  )
}

const code = 'font-mono text-code'

export function CostsPage({
  project,
  onProject,
}: {
  /** `owner/name`, or every project without it. */
  project?: string
  onProject: (project: string | undefined) => void
}) {
  const [period, setPeriod] = useState<Period>('month')
  const query = useQuery(costsOverviewQuery(period === 'all' ? undefined : period, project))
  const data = query.data

  return (
    <>
      <PageHeader
        title="Costs"
        description={
          project
            ? `Agent session costs for ${project}.`
            : 'Agent session costs across all projects.'
        }
        actions={
          <div className="flex flex-wrap items-center gap-2">
            <ProjectSelect value={project} onChange={onProject} />
            <PeriodSelect value={period} onChange={setPeriod} />
          </div>
        }
        stackActions
      />

      {query.isPending ? (
        <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
          {Array.from({ length: 4 }, (_, i) => (
            <Skeleton key={i} className="h-20" />
          ))}
        </div>
      ) : !data ? (
        <ErrorState error={query.error} retry={() => void query.refetch()} />
      ) : data.summary.session_count === 0 ? (
        <Card>
          {project ? (
            <EmptyState icon={DollarSign} title={`No session costs for ${project}`}>
              No agent session of this project ran in this period. Try another period or all
              projects.
            </EmptyState>
          ) : (
            <EmptyState icon={DollarSign} title="No session costs recorded yet">
              Costs are recorded as agent sessions run.
            </EmptyState>
          )}
        </Card>
      ) : (
        <>
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            <Tile value={usd(data.summary.total_cost_usd)} label="Total cost" />
            <Tile value={String(data.summary.session_count)} label="Sessions" />
            <Tile
              value={tokens(data.summary.total_input_tokens + data.summary.total_output_tokens)}
              label="Total tokens"
            />
            <Tile value={duration(data.summary.total_duration_secs)} label="Total duration" />
          </div>

          {project ? null : (
            <BreakdownTable
              id="by-project"
              title="By project"
              keyHeader="Project"
              rows={data.by_project}
              rowKey={(row) => row.key}
              renderKey={(row) => (
                <Link
                  to="/costs"
                  search={{ project: row.key }}
                  className={`${code} rounded-sm text-foreground after:absolute after:inset-0 hover:text-primary focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none`}
                >
                  {row.key}
                </Link>
              )}
            />
          )}
          <BreakdownTable
            id="by-profile"
            title="By profile"
            keyHeader="Profile"
            rows={data.by_profile}
            rowKey={(row) => row.profile_id ?? ''}
            renderKey={(row) => (
              <span className="flex flex-wrap items-baseline gap-x-2">
                <span className={row.name ? undefined : 'text-muted-foreground'}>
                  {profileLabel(row)}
                </span>
                {row.role ? (
                  <span className="text-label text-muted-foreground">{row.role}</span>
                ) : null}
              </span>
            )}
          />
          {project ? (
            <>
              <BreakdownTable
                id="by-model"
                title="By model"
                keyHeader="Model"
                rows={data.by_model}
                rowKey={(row) => row.key}
                renderKey={(row) => <span className={code}>{row.key}</span>}
              />
              <BreakdownTable
                id="by-runtime"
                title="By runtime"
                keyHeader="Runtime"
                rows={data.by_runtime}
                rowKey={(row) => row.key}
                renderKey={(row) => <span className={code}>{row.key}</span>}
              />
            </>
          ) : null}
        </>
      )}
    </>
  )
}
