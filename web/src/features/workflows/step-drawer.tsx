import { useQuery } from '@tanstack/react-query'
import { ArrowRightLeft } from 'lucide-react'
import type { ReactNode } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { EventRow } from '@/features/tickets/timeline'
import { stepQuery } from '@/lib/api/workflow-queries'
import type { Intervention, Outcome, StepRun, WorkflowNode } from '@/lib/api/workflow-types'
import { describe } from '@/lib/events'
import { relative, stamp } from '@/lib/format'
import { KIND_LABEL } from '@/lib/workflows'
import { Drawer } from './drawer'
import { InterventionForm } from './intervention-form'
import { StepStatusBadge } from './run-status'
import { KIND_ICON, nodeSummary } from './step-node'

function Item({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid grid-cols-[7rem_1fr] gap-3 text-body-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </div>
  )
}

function Bullets({ title, items }: { title: string; items: ReactNode[] }) {
  if (items.length === 0) return null
  return (
    <div className="flex flex-col gap-1">
      <h3 className="text-label text-muted-foreground">{title}</h3>
      <ul className="flex list-disc flex-col gap-0.5 pl-5 text-body-sm">
        {items.map((it, n) => (
          <li key={n}>{it}</li>
        ))}
      </ul>
    </div>
  )
}

function OutcomeView({ outcome }: { outcome: Outcome }) {
  const outputs = Object.entries(outcome.outputs ?? {})
  return (
    <div className="flex flex-col gap-4">
      {outcome.summary ? <p className="text-body-sm">{outcome.summary}</p> : null}
      {outcome.error ? <p className="text-body-sm text-destructive">{outcome.error}</p> : null}
      {outputs.length ? (
        <dl className="flex flex-col gap-1.5 rounded-md border border-border p-3">
          {outputs.map(([k, v]) => (
            <Item key={k} label={k}>
              <span className="font-mono">{JSON.stringify(v)}</span>
            </Item>
          ))}
        </dl>
      ) : null}
      {outcome.handover ? (
        <div className="flex flex-col gap-1 rounded-md border border-info/40 bg-info/10 p-3 text-body-sm">
          <p className="flex items-center gap-2 text-info">
            <ArrowRightLeft className="size-4" aria-hidden="true" />
            Handed over to <span className="font-mono">{outcome.handover.to}</span>
          </p>
          {outcome.handover.reason ? <p>{outcome.handover.reason}</p> : null}
          {outcome.handover.context ? (
            <p className="whitespace-pre-wrap text-muted-foreground">{outcome.handover.context}</p>
          ) : null}
        </div>
      ) : null}
      <Bullets
        title="Artifacts"
        items={(outcome.artifacts ?? []).map((a) => (
          <span key={a.path}>
            <span className="font-mono">{a.path}</span>
            {a.description ? ` — ${a.description}` : ''}
          </span>
        ))}
      />
      <Bullets title="Assumptions" items={outcome.assumptions ?? []} />
      <Bullets
        title="Questions"
        items={(outcome.questions ?? []).map((q) => (
          <span key={q.text}>
            {q.text} {q.essential ? <Badge tone="warning">essential</Badge> : null}
          </span>
        ))}
      />
      <Bullets
        title="Files changed"
        items={(outcome.files ?? []).map((f) => (
          <span key={f} className="font-mono">
            {f}
          </span>
        ))}
      />
    </div>
  )
}

function Attempts({ attempts }: { attempts: StepRun[] }) {
  return (
    <ol className="flex flex-col gap-2">
      {attempts.toReversed().map((a) => (
        <li key={a.id} className="flex flex-col gap-1 rounded-md border border-border p-3">
          <div className="flex items-center justify-between gap-2">
            <span className="text-control">Attempt {a.attempt}</span>
            <StepStatusBadge state={a.status} />
          </div>
          <p className="text-label text-muted-foreground" title={stamp(a.started_at)}>
            {a.agent ? <span className="font-mono">{a.agent}</span> : null}
            {a.agent ? ' · ' : ''}
            {a.started_at ? `started ${relative(a.started_at)}` : 'not started'}
          </p>
          {a.outcome?.summary || a.outcome?.error ? (
            <p className="text-body-sm">{a.outcome.error ?? a.outcome.summary}</p>
          ) : null}
        </li>
      ))}
    </ol>
  )
}

/** One step of a run: what it did, its attempts, its log and what it asks of you. */
export function StepDrawer({
  runId,
  node,
  step,
  open,
  live,
  onClose,
}: {
  runId: number
  node: WorkflowNode
  step: StepRun | undefined
  open: Intervention | undefined
  live: boolean
  onClose: () => void
}) {
  const detail = useQuery({
    ...stepQuery(runId, step?.id ?? 0, live),
    enabled: step !== undefined,
  })
  return (
    <Drawer
      open
      onClose={onClose}
      icon={KIND_ICON[node.kind]}
      title={node.name}
      description={
        <>
          {KIND_LABEL[node.kind]} · <span className="font-mono">{nodeSummary(node)}</span>
          {step && step.visit > 1 ? ` · visit ${step.visit}` : ''}
        </>
      }
    >
      <div className="flex items-center gap-2">
        <StepStatusBadge state={step?.status ?? 'idle'} />
        {step ? (
          <span className="text-label text-muted-foreground">
            Attempt {step.attempt}
            {step.finished_at ? ` · ended ${relative(step.finished_at)}` : ''}
          </span>
        ) : null}
      </div>
      {open ? <InterventionForm request={open} /> : null}
      {!step ? (
        <EmptyState icon={KIND_ICON[node.kind]} title="The run has not reached this step" />
      ) : (
        <Tabs defaultValue="overview" className="flex flex-col gap-4">
          <TabsList aria-label="Step">
            <TabsTrigger value="overview">Overview</TabsTrigger>
            <TabsTrigger value="attempts">Attempts</TabsTrigger>
            <TabsTrigger value="activity">Activity</TabsTrigger>
          </TabsList>
          <TabsContent value="overview">
            {step.outcome ? (
              <OutcomeView outcome={step.outcome} />
            ) : (
              <p className="text-body-sm text-muted-foreground">No outcome yet.</p>
            )}
          </TabsContent>
          <TabsContent value="attempts">
            {detail.data ? (
              <Attempts attempts={detail.data.attempts} />
            ) : detail.isError ? (
              <ErrorState error={detail.error} retry={() => void detail.refetch()} />
            ) : (
              <Skeleton className="h-24" />
            )}
          </TabsContent>
          <TabsContent value="activity">
            {detail.data ? (
              detail.data.events.length ? (
                <ol className="-mx-2">
                  {detail.data.events.map((e) => (
                    <EventRow key={e.id} event={e} view={describe(e)} />
                  ))}
                </ol>
              ) : (
                <p className="text-body-sm text-muted-foreground">No events yet.</p>
              )
            ) : (
              <Skeleton className="h-24" />
            )}
          </TabsContent>
        </Tabs>
      )}
    </Drawer>
  )
}
