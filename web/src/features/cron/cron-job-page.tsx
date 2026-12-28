import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { CalendarX, History, Pause, Pencil, Play, Trash2 } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { EmptyState, ErrorState, errorText, PageHeader } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { ApiError } from '@/lib/api/client'
import { cronJobQuery, cronLogsQuery, useDeleteCronJob } from '@/lib/api/queries'
import type { CronJob, CronLog } from '@/lib/api/types'
import { dayTime, elapsed, relative, stamp } from '@/lib/format'
import { useTimeZone } from '@/lib/time-zone'
import { cn } from '@/lib/utils'
import { usePauseJob, useRunNow } from './cron-page'
import { CronJobDialog } from './job-dialog'
import { JOB_TYPE, JobStatusBadge, nextRunText, RunBadge } from './job-status'
import { describeSchedule } from './schedule'

const time = (iso: string, zone: string) =>
  new Date(iso).toLocaleTimeString(undefined, { timeZone: zone, hour12: false })

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex gap-4 border-b border-border py-2 last:border-b-0">
      <dt className="w-24 shrink-0 text-body-sm text-muted-foreground">{label}</dt>
      <dd className="min-w-0 flex-1 text-body-sm">{children}</dd>
    </div>
  )
}

function Details({ job }: { job: CronJob }) {
  const zone = useTimeZone()
  const repo = typeof job.config.repo === 'string' ? job.config.repo : null
  const work = String((job.type === 'shell' ? job.config.command : job.config.prompt) ?? '')
  const timeout = typeof job.config.timeout === 'number' ? job.config.timeout / 60 : 30
  return (
    <Card className="w-full shrink-0 lg:w-[25rem]">
      <CardHeader>
        <CardTitle>Details</CardTitle>
      </CardHeader>
      <dl className="px-5 pb-5">
        <Row label="Status">
          <JobStatusBadge job={job} />
        </Row>
        <Row label="Schedule">
          <span className="flex flex-col gap-0.5">
            <code className="font-mono">{job.schedule}</code>
            <span className="text-caption text-muted-foreground">
              {describeSchedule(job.schedule)}
            </span>
          </span>
        </Row>
        <Row label="Next run">
          {job.next_run
            ? `${dayTime(job.next_run, zone)} · ${nextRunText(job.next_run, zone)}`
            : '—'}
        </Row>
        <Row label="Last run">
          {job.last_run
            ? `${dayTime(job.last_run.started_at, zone)} · ${relative(job.last_run.started_at)}`
            : 'Never'}
        </Row>
        <Row label="Type">{JOB_TYPE[job.type]}</Row>
        <Row label={job.type === 'shell' ? 'Command' : 'Prompt'}>
          <pre
            className={cn(
              'rounded-md bg-muted px-2.5 py-2 text-caption whitespace-pre-wrap',
              job.type === 'shell' && 'font-mono',
            )}
          >
            {work}
          </pre>
        </Row>
        <Row label="Project">{repo ? <span className="font-mono">{repo}</span> : '—'}</Row>
        <Row label="Worktree">
          {job.config.worktree === true
            ? `Yes — a fresh branch cron/${job.name}`
            : repo
              ? 'No — runs in the project mirror'
              : 'No'}
        </Row>
        <Row label="Timeout">{timeout} min</Row>
        <Row label="Created">
          {new Date(job.created_at).toLocaleDateString(undefined, { timeZone: zone })} · updated{' '}
          {relative(job.updated_at)}
        </Row>
      </dl>
    </Card>
  )
}

function OutputBlock({
  label,
  text,
  error,
}: {
  label: string
  text: string | null
  error?: boolean
}) {
  return (
    <section className="flex flex-col gap-1.5">
      <h3 className="text-label text-muted-foreground uppercase">{label}</h3>
      <pre
        className={cn(
          'max-h-[28rem] overflow-auto rounded-md bg-muted px-3 py-2.5 font-mono text-caption whitespace-pre-wrap',
          !text && 'text-muted-foreground',
          text && error && 'text-destructive',
        )}
      >
        {text || '(empty)'}
      </pre>
    </section>
  )
}

function Output({ log }: { log: CronLog }) {
  const zone = useTimeZone()
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-3 md:border-l md:border-border md:pl-4">
      <div className="flex flex-wrap items-baseline gap-2">
        <h3 className="text-control font-semibold">Run of {dayTime(log.started_at, zone)}</h3>
        <span
          className="text-caption text-muted-foreground"
          title={`${stamp(log.started_at, zone)} → ${stamp(log.finished_at, zone) || '…'}`}
        >
          {time(log.started_at, zone)} → {log.finished_at ? time(log.finished_at, zone) : '…'}
          {log.exit_code === null ? ' · still running' : ` · exit ${log.exit_code}`}
        </span>
      </div>
      {log.exit_code === null ? (
        <p className="text-body-sm text-muted-foreground">Still running…</p>
      ) : (
        <>
          <OutputBlock label="stdout" text={log.stdout} />
          <OutputBlock label="stderr" text={log.stderr} error />
        </>
      )}
    </div>
  )
}

function Runs({ job, run, onRun }: { job: CronJob; run?: number; onRun: (id: number) => void }) {
  const zone = useTimeZone()
  const logs = useQuery(cronLogsQuery(job.id))
  const list = logs.data ?? []
  const shown = list.find((l) => l.id === run) ?? list[0]
  let body: ReactNode
  if (logs.isError) body = <ErrorState error={logs.error} retry={() => void logs.refetch()} />
  else if (!logs.data) body = <Skeleton className="h-48" />
  else if (!shown)
    body = (
      <EmptyState icon={History} title="Not run yet">
        {job.next_run
          ? `It runs next ${nextRunText(job.next_run, zone)}.`
          : job.enabled
            ? 'Its schedule never comes round; run it by hand.'
            : 'It is paused; run it by hand.'}
      </EmptyState>
    )
  else
    body = (
      <div className="flex flex-col gap-4 md:flex-row">
        <ul className="flex shrink-0 flex-col gap-0.5 md:w-60" aria-label="Runs">
          {list.map((l) => (
            <li key={l.id}>
              <button
                type="button"
                onClick={() => onRun(l.id)}
                aria-current={l.id === shown.id ? 'true' : undefined}
                className={cn(
                  'flex w-full items-center gap-2.5 rounded-md px-3 py-2.5 text-left hover:bg-muted',
                  l.id === shown.id && 'bg-secondary hover:bg-secondary',
                )}
              >
                <span className="w-[4.5rem] shrink-0">
                  <RunBadge run={l} />
                </span>
                <span className="flex min-w-0 flex-col">
                  <span className={cn('text-body-sm', l.id === shown.id && 'font-medium')}>
                    {dayTime(l.started_at, zone)}
                  </span>
                  <span className="text-caption text-muted-foreground">
                    {l.finished_at ? `took ${elapsed(l.started_at, l.finished_at)}` : 'running'}
                  </span>
                </span>
              </button>
            </li>
          ))}
        </ul>
        <Output log={shown} />
      </div>
    )
  return (
    <Card className="min-w-0 flex-1">
      <CardHeader>
        <CardTitle>Runs</CardTitle>
        <CardDescription>Each run keeps its exit code and output for 7 days.</CardDescription>
      </CardHeader>
      <div className="px-5 pt-2 pb-5">{body}</div>
    </Card>
  )
}

function Actions({ job }: { job: CronJob }) {
  const pause = usePauseJob(job)
  const now = useRunNow(job)
  const remove = useDeleteCronJob(job.id)
  const navigate = useNavigate()
  const [editing, setEditing] = useState(false)
  const del = () =>
    remove.mutate(undefined, {
      onSuccess: () => {
        toast.success(`Deleted ${job.name}`)
        void navigate({ to: '/cron' })
      },
      onError: (e) => toast.error('Could not delete the job', errorText(e)),
    })
  return (
    <div className="flex flex-wrap gap-2">
      <Button onClick={now.run} disabled={now.busy}>
        <Play />
        Run now
      </Button>
      <Button onClick={pause.toggle} disabled={pause.busy}>
        {job.enabled ? <Pause /> : <Play />}
        {job.enabled ? 'Pause' : 'Resume'}
      </Button>
      <Button onClick={() => setEditing(true)}>
        <Pencil />
        Edit
      </Button>
      <Confirm
        trigger={
          <Button variant="destructive" disabled={remove.isPending}>
            <Trash2 />
            Delete
          </Button>
        }
        title={`Delete ${job.name}?`}
        description="The job and all its logs are deleted for good."
        confirm="Delete"
        destructive
        onConfirm={del}
      />
      <CronJobDialog job={job} open={editing} onOpenChange={setEditing} />
    </div>
  )
}

/** One cron job: what it runs and when, and what its runs printed. */
export function CronJobPage({
  id,
  run,
  onRun,
}: {
  id: number
  run?: number
  onRun: (run: number) => void
}) {
  const job = useQuery(cronJobQuery(id))
  if (job.isError && !job.data) {
    const missing = job.error instanceof ApiError && job.error.status === 404
    return (
      <>
        <PageHeader
          title="Cron job"
          crumbs={[{ label: 'Cron', to: '/cron' }, { label: `#${id}` }]}
        />
        {missing ? (
          <Card>
            <EmptyState icon={CalendarX} title="This cron job does not exist">
              <Link to="/cron" className="text-primary hover:underline">
                Back to Cron
              </Link>
            </EmptyState>
          </Card>
        ) : (
          <ErrorState error={job.error} retry={() => void job.refetch()} />
        )}
      </>
    )
  }
  if (!job.data) return <Skeleton className="h-96" />
  const j = job.data
  const repo = typeof j.config.repo === 'string' ? ` · ${j.config.repo}` : ''
  return (
    <>
      <PageHeader
        title={j.name}
        crumbs={[{ label: 'Cron', to: '/cron' }, { label: j.name }]}
        description={`${JOB_TYPE[j.type]} · ${describeSchedule(j.schedule)}${repo}`}
        actions={<Actions job={j} />}
      />
      <div className="flex flex-col-reverse items-start gap-6 lg:flex-row">
        <Runs job={j} run={run} onRun={onRun} />
        <Details job={j} />
      </div>
    </>
  )
}
