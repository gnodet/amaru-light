import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ArrowRightLeft, Ban, ExternalLink, Hand } from 'lucide-react'
import { useMemo } from 'react'
import { ReactFlowProvider } from '@xyflow/react'
import { Confirm } from '@/components/app/confirm-button'
import { ErrorState, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { useProject } from '@/features/projects/project-context'
import { runQuery, useCancelRun } from '@/lib/api/workflow-queries'
import type { Intervention, RunDetail, StepRun } from '@/lib/api/workflow-types'
import { relative, stamp } from '@/lib/format'
import { isActiveRun, latestSteps, toFlow } from '@/lib/workflows'
import { ASKS } from './intervention-form'
import { RunStatusBadge } from './run-status'
import { StepDrawer } from './step-drawer'
import { WorkflowCanvas, styleEdges } from './workflow-canvas'

function duration(from: string, to: string | null): string {
  const ms = (to ? Date.parse(to) : Date.now()) - Date.parse(from)
  const min = Math.floor(ms / 60_000)
  if (min < 1) return 'under a minute'
  if (min < 60) return `${min} min`
  return `${Math.floor(min / 60)} h ${min % 60} min`
}

function Waiting({
  open,
  names,
  onOpen,
}: {
  open: Intervention[]
  names: Map<string, string>
  onOpen: (node: string) => void
}) {
  if (open.length === 0) return null
  return (
    <section
      aria-label="Waiting for you"
      className="flex flex-col gap-2 rounded-xl border border-warning/40 bg-warning/10 p-4"
    >
      <p className="flex items-center gap-2 text-control text-warning">
        <Hand className="size-4" aria-hidden="true" />
        The run waits for you
      </p>
      <ul className="flex flex-col gap-1">
        {open.map((i) => (
          <li key={i.id} className="flex flex-wrap items-center gap-2 text-body-sm">
            <Badge tone="warning">{ASKS[i.kind]}</Badge>
            <span>{names.get(i.node) ?? i.node}</span>
            <Button size="sm" variant="link" onClick={() => onOpen(i.node)}>
              Answer
            </Button>
          </li>
        ))}
      </ul>
    </section>
  )
}

/** Steps that handed their work on, oldest first. */
function Handovers({
  steps,
  names,
  onOpen,
}: {
  steps: StepRun[]
  names: Map<string, string>
  onOpen: (node: string) => void
}) {
  const handed = steps.filter((s) => s.outcome?.handover)
  if (handed.length === 0) return null
  return (
    <Card>
      <CardHeader>
        <CardTitle>Handovers</CardTitle>
      </CardHeader>
      <CardContent>
        <ol className="flex flex-col gap-3">
          {handed.map((s) => {
            const h = s.outcome!.handover!
            return (
              <li key={s.id} className="flex flex-col gap-1 border-l-2 border-info/50 pl-3">
                <p className="flex flex-wrap items-center gap-2 text-body-sm">
                  <button type="button" className="hover:underline" onClick={() => onOpen(s.node)}>
                    {names.get(s.node) ?? s.node}
                  </button>
                  <ArrowRightLeft className="size-3.5 text-info" aria-hidden="true" />
                  <button type="button" className="hover:underline" onClick={() => onOpen(h.to)}>
                    {names.get(h.to) ?? h.to}
                  </button>
                  <span className="text-label text-muted-foreground" title={stamp(s.finished_at)}>
                    {relative(s.finished_at)}
                  </span>
                </p>
                {h.reason ? <p className="text-body-sm">{h.reason}</p> : null}
                {h.context ? (
                  <p className="text-body-sm whitespace-pre-wrap text-muted-foreground">
                    {h.context}
                  </p>
                ) : null}
              </li>
            )
          })}
        </ol>
      </CardContent>
    </Card>
  )
}

function Monitor({
  detail,
  node,
  onNode,
}: {
  detail: RunDetail
  node?: string
  onNode: (node: string | undefined) => void
}) {
  const { run, graph, steps, interventions } = detail
  const live = isActiveRun(run.status)
  const flow = useMemo(() => toFlow(graph, [], steps), [graph, steps])
  const latest = useMemo(() => latestSteps(steps), [steps])
  const names = new Map(graph.nodes.map((n) => [n.id, n.name]))
  const open = interventions.filter((i) => i.status === 'open')
  const chosen = node ? graph.nodes.find((n) => n.id === node) : undefined

  return (
    <div className="flex flex-col gap-4">
      <Waiting open={open} names={names} onOpen={onNode} />
      <div className="relative h-[calc(100dvh-22rem)] min-h-[24rem] overflow-hidden rounded-xl border border-border">
        <ReactFlowProvider>
          <WorkflowCanvas
            label={`Run ${run.id} of ${run.workflow_name}`}
            nodes={flow.nodes.map((n) => ({ ...n, selected: n.id === node }))}
            edges={styleEdges(flow.edges, null)}
            editable={false}
            onNodeClick={onNode}
            onPaneClick={() => onNode(undefined)}
          />
        </ReactFlowProvider>
      </div>
      <Handovers steps={steps} names={names} onOpen={onNode} />
      {chosen ? (
        <StepDrawer
          key={chosen.id}
          runId={run.id}
          node={chosen}
          step={latest.get(chosen.id)}
          open={open.find((i) => i.node === chosen.id)}
          live={live}
          onClose={() => onNode(undefined)}
        />
      ) : null}
    </div>
  )
}

/** One run of a workflow, live while it runs. */
export function MonitorPage({
  id,
  node,
  onNode,
}: {
  id: number
  node?: string
  onNode: (node: string | undefined) => void
}) {
  const { owner, name } = useProject()
  const detail = useQuery(runQuery(id))
  const cancel = useCancelRun(id)

  if (detail.isError) return <ErrorState error={detail.error} retry={() => void detail.refetch()} />
  if (!detail.data) return <Skeleton className="h-[32rem]" />
  const { run } = detail.data

  const stop = async () => {
    try {
      await cancel.mutateAsync()
      toast.success(`Cancelled run ${run.id}`, 'The ticket is cancelled with it.')
    } catch (error) {
      toast.error('Could not cancel the run', errorText(error))
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-col gap-1">
          <div className="flex flex-wrap items-center gap-2">
            <Link
              to="/projects/$owner/$name/workflows"
              params={{ owner, name }}
              className="text-label text-muted-foreground hover:text-foreground hover:underline"
            >
              Runs
            </Link>
            <span className="text-label text-muted-foreground">/</span>
            <h2 className="truncate text-subheading">
              #{run.number} {run.title}
            </h2>
            <RunStatusBadge status={run.status} />
          </div>
          <p className="text-label text-muted-foreground">
            Run {run.id} ·{' '}
            <Link
              to="/projects/$owner/$name/workflows/$id"
              params={{ owner, name, id: run.workflow_id }}
              search={{ v: run.version }}
              className="hover:text-foreground hover:underline"
            >
              {run.workflow_name} v{run.version}
            </Link>{' '}
            · started <span title={stamp(run.started_at)}>{relative(run.started_at)}</span> ·{' '}
            {duration(run.started_at, run.finished_at)}
          </p>
          {run.error ? <p className="text-body-sm text-destructive">{run.error}</p> : null}
        </div>
        <div className="flex flex-wrap gap-2">
          <Button size="sm" asChild>
            <Link to="/tickets/$id" params={{ id: run.ticket_id }}>
              <ExternalLink />
              Ticket
            </Link>
          </Button>
          {isActiveRun(run.status) ? (
            <Confirm
              trigger={
                <Button size="sm" variant="destructive" disabled={cancel.isPending}>
                  <Ban />
                  Cancel run
                </Button>
              }
              title={`Cancel run ${run.id}?`}
              description="The run stops and its ticket is cancelled with it."
              confirm="Cancel run"
              destructive
              onConfirm={() => void stop()}
            />
          ) : null}
        </div>
      </div>
      <Monitor detail={detail.data} node={node} onNode={onNode} />
    </div>
  )
}
