import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Plus, Tags, Workflow as WorkflowIcon } from 'lucide-react'
import { useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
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
import { mappingsQuery, workflowsQuery } from '@/lib/api/workflow-queries'
import type { Mapping, Workflow } from '@/lib/api/workflow-types'
import { relative } from '@/lib/format'
import { MappingDialog } from './mapping-dialog'
import { NewWorkflowDialog } from './new-workflow-dialog'
import { RunsCard } from './runs-card'

/** Labels that pick a workflow; the empty label is the project's default. */
function labelsOf(id: string, mappings: Mapping[]): string[] {
  return mappings.filter((m) => m.workflow_id === id).map((m) => m.label || 'default')
}

function VersionBadges({ flow }: { flow: Workflow }) {
  return (
    <div className="flex flex-wrap gap-1">
      {flow.builtin ? <Badge tone="neutral">Built-in</Badge> : null}
      {flow.published ? (
        <Badge tone="success">Published v{flow.published}</Badge>
      ) : (
        <Badge tone="muted">Not published</Badge>
      )}
      {flow.draft ? <Badge tone="warning">Draft v{flow.draft}</Badge> : null}
    </div>
  )
}

function WorkflowRow({ flow, labels }: { flow: Workflow; labels: string[] }) {
  const { owner, name } = useProject()
  return (
    <TableRow>
      <TableCell className="max-w-md">
        <Link
          to="/projects/$owner/$name/workflows/$id"
          params={{ owner, name, id: flow.id }}
          className="text-control text-foreground hover:underline"
        >
          {flow.name}
        </Link>
        {flow.description ? (
          <p className="truncate text-label text-muted-foreground">{flow.description}</p>
        ) : null}
      </TableCell>
      <TableCell>
        <VersionBadges flow={flow} />
      </TableCell>
      <TableCell>
        {labels.length ? (
          <div className="flex flex-wrap gap-1">
            {labels.map((l) => (
              <Badge key={l} tone={l === 'default' ? 'primary' : 'neutral'} className="font-mono">
                {l}
              </Badge>
            ))}
          </div>
        ) : (
          <span className="text-muted-foreground">—</span>
        )}
      </TableCell>
      <TableCell className="text-muted-foreground">{relative(flow.updated_at)}</TableCell>
    </TableRow>
  )
}

function WorkflowsCard() {
  const { project } = useProject()
  const flows = useQuery(workflowsQuery(project.repo))
  const mappings = useQuery(mappingsQuery(project.repo))
  const [creating, setCreating] = useState(false)
  const [mapping, setMapping] = useState(false)
  const list = (flows.data ?? []).filter((f) => !f.archived)

  return (
    <Card>
      <CardHeader className="flex-row flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-64 flex-1 flex-col gap-1">
          <CardTitle>Workflows</CardTitle>
          <CardDescription>
            How the engine takes this project's tickets from issue to pull request. Labels pick the
            workflow; without one mapped, tickets follow the built-in pipeline.
          </CardDescription>
        </div>
        <div className="flex gap-2">
          <Button size="sm" onClick={() => setMapping(true)} disabled={!flows.data}>
            <Tags />
            Labels
          </Button>
          <Button size="sm" variant="primary" onClick={() => setCreating(true)}>
            <Plus />
            New workflow
          </Button>
        </div>
      </CardHeader>
      {flows.isError ? (
        <ErrorState error={flows.error} retry={() => void flows.refetch()} />
      ) : !flows.data ? (
        <Skeleton className="m-5 h-32" />
      ) : list.length === 0 ? (
        <EmptyState icon={WorkflowIcon} title="No workflows yet">
          Create one to give this project its own steps.
        </EmptyState>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Name</TableHead>
              <TableHead>Versions</TableHead>
              <TableHead>Labels</TableHead>
              <TableHead>Updated</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {list.map((f) => (
              <WorkflowRow key={f.id} flow={f} labels={labelsOf(f.id, mappings.data ?? [])} />
            ))}
          </TableBody>
        </Table>
      )}
      <NewWorkflowDialog open={creating} onOpenChange={setCreating} workflows={list} />
      {mapping && flows.data && mappings.data ? (
        <MappingDialog open onOpenChange={setMapping} workflows={list} mappings={mappings.data} />
      ) : null}
    </Card>
  )
}

/** The project's workflows, the labels that pick them, and their runs. */
export function WorkflowsTab({ page, onPage }: { page: number; onPage: (page: number) => void }) {
  return (
    <div className="flex flex-col gap-6">
      <WorkflowsCard />
      <RunsCard page={page} onPage={onPage} />
    </div>
  )
}
