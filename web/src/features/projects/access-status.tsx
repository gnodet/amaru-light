import { LoaderCircle, PlugZap } from 'lucide-react'
import { useRef } from 'react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { toast } from '@/components/ui/toast'
import { useTestAccess } from '@/lib/api/config-queries'
import type { AccessReport, Project, SetupCheck } from '@/lib/api/types'
import { accessBadge, accessToast, checkBadge, summarize } from '@/lib/access'
import { relative } from '@/lib/format'
import { Section } from './section'

/** Run the access check of `repo`, and say how it came out in a toast. The
 *  toast comes even when the caller is gone by then (the wizard closes once
 *  the project is saved); the project card gets the report from `/api/info`.
 *  Only the latest check answers: an older one that ends late is ignored. */
export function useAccessCheck() {
  const test = useTestAccess()
  const latest = useRef(0)
  const run = (repo: string, onDone?: (report: AccessReport) => void) => {
    const seq = ++latest.current
    test.mutateAsync(repo).then(
      (report) => {
        if (seq !== latest.current) return
        const t = accessToast(repo, report)
        if (t.ok) toast.success(t.title)
        else toast.error(t.title, t.detail)
        onDone?.(report)
      },
      (e: unknown) => {
        if (seq === latest.current) toast.error(`Could not check ${repo}`, errorText(e))
      },
    )
  }
  return { run, pending: test.isPending }
}

/** The overall badge of a project's last access check. */
export function AccessBadge({ report }: { report: AccessReport | null }) {
  const { tone, label } = accessBadge(summarize(report).status)
  return <Badge tone={tone}>{label}</Badge>
}

/** A badge in the projects list, only when the last check found a problem. */
export function AccessProblem({ report }: { report: AccessReport | null }) {
  const { status, problems } = summarize(report)
  if (status !== 'fail' && status !== 'warn') return null
  const { tone } = accessBadge(status)
  return (
    <Badge tone={tone} title={problems.map((c) => `${c.label}: ${c.detail}`).join('\n')}>
      <PlugZap aria-hidden="true" />
      {status === 'fail' ? 'access fails' : 'access needs a look'}
    </Badge>
  )
}

/** Each check: its badge, its name and what it found. */
function CheckList({ checks }: { checks: SetupCheck[] }) {
  return (
    <ul className="flex flex-col divide-y divide-border">
      {checks.map((c) => {
        const { tone, label } = checkBadge(c.status)
        return (
          <li key={c.id} className="flex flex-col gap-1 py-2.5">
            <span className="flex flex-wrap items-center gap-2">
              <span className="text-body-sm font-medium">{c.label}</span>
              <Badge tone={tone}>{label}</Badge>
            </span>
            <span className="text-label break-words text-muted-foreground">{c.detail}</span>
          </li>
        )
      })}
    </ul>
  )
}

/** The checks that need a look, shown in the editor after a save. */
export function AccessWarnings({ report }: { report: AccessReport }) {
  const { problems } = summarize(report)
  if (!problems.length) return null
  return (
    <div role="alert" className="flex flex-col gap-1 rounded-md border border-warning/40 p-3">
      <span className="text-body-sm font-medium text-warning">
        Saved, but the access check found a problem
      </span>
      <CheckList checks={problems} />
    </div>
  )
}

/** The project's last access check, and a button to run it again: catches a
 *  token that expires or is revoked after the project was saved. */
export function AccessCard({ project: p }: { project: Project }) {
  const check = useAccessCheck()
  const report = p.access
  return (
    <Section
      icon={PlugZap}
      title="Connection"
      description="Whether Amaru can read the repository, push its branches, act as the bot and sign in to Jira."
    >
      <div className="flex flex-col gap-3">
        <span className="flex flex-wrap items-center gap-2">
          <AccessBadge report={report} />
          <span className="text-label text-muted-foreground">
            {report
              ? `Checked ${relative(report.checked_at)}`
              : 'Not checked since the daemon started'}
          </span>
        </span>
        {report ? <CheckList checks={report.checks} /> : null}
        <div>
          <Button disabled={check.pending} onClick={() => check.run(p.repo)}>
            {check.pending ? <LoaderCircle className="animate-spin" /> : <PlugZap />}
            Test connection
          </Button>
        </div>
      </div>
    </Section>
  )
}
