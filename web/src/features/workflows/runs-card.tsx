import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { History, Play } from 'lucide-react'
import { useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Pagination } from '@/components/app/pagination'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { useProject } from '@/features/projects/project-context'
import { runsQuery } from '@/lib/api/workflow-queries'
import type { Run } from '@/lib/api/workflow-types'
import { relative } from '@/lib/format'
import { RunStatusBadge } from './run-status'
import { StartRunDialog } from './start-run-dialog'

const PER_PAGE = 20

function RunRow({ run }: { run: Run }) {
  const { owner, name } = useProject()
  return (
    <TableRow>
      <TableCell className="max-w-md">
        <Link
          to="/projects/$owner/$name/runs/$runId"
          params={{ owner, name, runId: run.id }}
          className="text-control text-foreground hover:underline"
        >
          #{run.number} {run.title}
        </Link>
        <p className="text-label text-muted-foreground">Run {run.id}</p>
      </TableCell>
      <TableCell>
        <span className="text-foreground">{run.workflow_name}</span>{' '}
        <Badge tone="muted">v{run.version}</Badge>
      </TableCell>
      <TableCell>
        <RunStatusBadge status={run.status} />
      </TableCell>
      <TableCell className="text-muted-foreground">{relative(run.started_at)}</TableCell>
      <TableCell className="text-muted-foreground">
        {run.finished_at ? relative(run.finished_at) : '—'}
      </TableCell>
    </TableRow>
  )
}

/** The project's runs, newest first, with a way to start one on an issue. */
export function RunsCard({ page, onPage }: { page: number; onPage: (page: number) => void }) {
  const { project } = useProject()
  const runs = useQuery(runsQuery({ repo: project.repo, page, perPage: PER_PAGE }))
  const [starting, setStarting] = useState(false)

  return (
    <Card>
      <CardHeader className="flex-row flex-wrap items-start justify-between gap-3">
        <div className="flex flex-col gap-1">
          <CardTitle>Runs</CardTitle>
          <CardDescription>
            Each run follows one ticket through the workflow version it started with.
          </CardDescription>
        </div>
        <Button size="sm" onClick={() => setStarting(true)}>
          <Play />
          Run on an issue
        </Button>
      </CardHeader>
      {runs.isError ? (
        <ErrorState error={runs.error} retry={() => void runs.refetch()} />
      ) : !runs.data ? (
        <Skeleton className="m-5 h-32" />
      ) : runs.data.total === 0 ? (
        <EmptyState icon={History} title="No runs yet">
          A run starts when a ticket with a mapped label is claimed, or when you start one.
        </EmptyState>
      ) : (
        <>
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Issue</TableHead>
                <TableHead>Workflow</TableHead>
                <TableHead>Status</TableHead>
                <TableHead>Started</TableHead>
                <TableHead>Ended</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {runs.data.runs.map((r) => (
                <RunRow key={r.id} run={r} />
              ))}
            </TableBody>
          </Table>
          <Pagination
            page={page}
            perPage={PER_PAGE}
            total={runs.data.total}
            noun="runs"
            busy={runs.isFetching}
            onPage={onPage}
          />
        </>
      )}
      {starting ? <StartRunDialog onOpenChange={setStarting} /> : null}
    </Card>
  )
}
