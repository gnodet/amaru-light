import { useQuery } from '@tanstack/react-query'
import {
  ArrowRight,
  CircleCheck,
  CircleMinus,
  CircleX,
  KeyRound,
  LoaderCircle,
  Plus,
  RefreshCw,
  TriangleAlert,
} from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Callout, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { toast } from '@/components/ui/toast'
import { AccountRow } from '@/features/agents/account-row'
import { Field } from '@/features/agents/field'
import { RuntimeCard } from '@/features/agents/runtime-card'
import {
  checksQuery,
  policyQuery,
  secretsQuery,
  useSavePolicy,
  useSaveProject,
  useSaveRuntime,
} from '@/lib/api/config-queries'
import { accountsQuery, infoQuery, runtimesQuery } from '@/lib/api/queries'
import type { CheckStatus, Policy, PolicyView, SetupCheck } from '@/lib/api/types'
import { emptyRuntime, projectOf, projectProblem } from '@/lib/setup'
import { SecretDialog } from './dialogs'
import { emptyProject, ProjectFields } from './project-form'

/** What a step's footer does: go back, and continue (or a step's own action). */
export interface Nav {
  back?: () => void
  next: () => void
}

function Footer({
  nav,
  label = 'Continue',
  busy = false,
  onNext,
}: {
  nav: Nav
  label?: string
  busy?: boolean
  onNext?: () => void
}) {
  return (
    <div className="flex items-center gap-2 pt-2">
      {nav.back ? (
        <Button variant="ghost" onClick={nav.back}>
          Back
        </Button>
      ) : null}
      <Button variant="primary" className="ml-auto" disabled={busy} onClick={onNext ?? nav.next}>
        {busy ? <LoaderCircle className="animate-spin" /> : null}
        {label}
        <ArrowRight />
      </Button>
    </div>
  )
}

const STATUS: Record<
  CheckStatus,
  { tone: 'success' | 'warning' | 'destructive' | 'muted'; icon: ReactNode; text: string }
> = {
  ok: { tone: 'success', icon: <CircleCheck />, text: 'ok' },
  warn: { tone: 'warning', icon: <TriangleAlert />, text: 'look' },
  fail: { tone: 'destructive', icon: <CircleX />, text: 'fails' },
  off: { tone: 'muted', icon: <CircleMinus />, text: 'off' },
}

export function CheckList({ checks }: { checks: SetupCheck[] }) {
  return (
    <ul className="flex flex-col divide-y divide-border">
      {checks.map((c, i) => {
        const s = STATUS[c.status]
        return (
          <li key={`${c.id}-${i}`} className="flex items-center gap-3 py-2.5">
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <span className="text-control">{c.label}</span>
              <span className="text-code break-words text-muted-foreground">{c.detail}</span>
            </div>
            <Badge tone={s.tone}>
              {s.icon}
              {s.text}
            </Badge>
          </li>
        )
      })}
    </ul>
  )
}

export function CheckStep({ nav }: { nav: Nav }) {
  const checks = useQuery(checksQuery)
  return (
    <>
      {checks.data ? (
        <CheckList checks={checks.data.checks} />
      ) : checks.error ? (
        <Callout tone="destructive">{errorText(checks.error)}</Callout>
      ) : (
        <Skeleton className="h-48" />
      )}
      <div className="flex items-center gap-2 pt-2">
        <Button disabled={checks.isFetching} onClick={() => void checks.refetch()}>
          <RefreshCw className={checks.isFetching ? 'animate-spin' : undefined} />
          Run checks again
        </Button>
        <Button variant="primary" className="ml-auto" onClick={nav.next}>
          Continue
          <ArrowRight />
        </Button>
      </div>
    </>
  )
}

/** The checks of one kind, run again on demand. */
function OwnChecks({ match }: { match: (c: SetupCheck) => boolean }) {
  const checks = useQuery(checksQuery)
  const own = checks.data?.checks.filter(match) ?? []
  return (
    <div className="flex flex-col gap-2 rounded-md bg-muted p-3">
      <div className="flex items-center gap-2">
        <span className="text-control">Checks</span>
        <Button
          size="sm"
          variant="ghost"
          className="ml-auto"
          disabled={checks.isFetching}
          onClick={() => void checks.refetch()}
        >
          <RefreshCw className={checks.isFetching ? 'animate-spin' : undefined} />
          Check again
        </Button>
      </div>
      {own.length ? <CheckList checks={own} /> : <Skeleton className="h-10" />}
    </div>
  )
}

export function GithubStep({ nav }: { nav: Nav }) {
  const secrets = useQuery(secretsQuery).data
  const [open, setOpen] = useState(false)
  const stored = secrets?.secrets.find((s) => s.name === 'GH_TOKEN')
  const inEnv = secrets?.suggested.find((s) => s.name === 'GH_TOKEN')?.in_env ?? false
  return (
    <>
      {inEnv ? (
        <Callout tone="info" title="GH_TOKEN comes from the daemon's environment">
          gh uses it; nothing to store here.
        </Callout>
      ) : (
        <div className="flex flex-wrap items-center gap-3">
          <p className="min-w-0 flex-1 text-body-sm text-muted-foreground">
            {stored
              ? 'A token is stored as the secret GH_TOKEN.'
              : 'Paste a token of the account Amaru acts as, or sign gh in on the daemon host.'}
          </p>
          <Button variant={stored ? 'outline' : 'primary'} onClick={() => setOpen(true)}>
            <KeyRound />
            {stored ? 'Replace token' : 'Add token'}
          </Button>
          <SecretDialog open={open} onOpenChange={setOpen} name="GH_TOKEN" />
        </div>
      )}
      <OwnChecks match={(c) => c.id === 'github' || c.id === 'bot'} />
      <Footer nav={nav} />
    </>
  )
}

export function RuntimeStep({ nav }: { nav: Nav }) {
  const runtimes = useQuery(runtimesQuery).data
  const accounts = useQuery(accountsQuery).data ?? []
  const add = useSaveRuntime()
  if (!runtimes) return <Skeleton className="h-48" />
  const installed = (name: string) =>
    runtimes.configured.some((r) => r.name === name && r.installed)
  return (
    <>
      {runtimes.configured.map((r) => (
        <div key={r.name} className="flex flex-col gap-2">
          <RuntimeCard runtime={r} />
          {accounts
            .filter((a) => a.runtime === r.name && a.builtin && !a.error)
            .map((a) => (
              <AccountRow key={a.id} account={a} installed={installed(r.name)} />
            ))}
        </div>
      ))}
      {runtimes.available.length ? (
        <div className="flex flex-col gap-2">
          <span className="text-control text-muted-foreground">
            {runtimes.configured.length ? 'Add another' : 'Pick an agent CLI'}
          </span>
          <div className="flex flex-wrap gap-2">
            {runtimes.available.map((r) => (
              <Button
                key={r.name}
                disabled={add.isPending}
                onClick={() =>
                  add.mutate(
                    { ...emptyRuntimeSpec(r.driver), name: r.name },
                    { onError: (e) => toast.error(`Could not add ${r.name}`, errorText(e)) },
                  )
                }
              >
                <Plus />
                {r.provider} · {r.name}
              </Button>
            ))}
          </div>
        </div>
      ) : null}
      <OwnChecks match={(c) => c.id === 'runtimes' || c.id.startsWith('runtime:')} />
      <Footer nav={nav} />
    </>
  )
}

function emptyRuntimeSpec(driver: Parameters<typeof emptyRuntime>[0]) {
  const form = emptyRuntime(driver)
  return { driver, args: form.args.split('\n').filter(Boolean) }
}

export function ProjectStep({ nav }: { nav: Nav }) {
  const info = useQuery(infoQuery).data
  const save = useSaveProject()
  const options = info?.agent_options ?? []
  const [form, setForm] = useState(() => emptyProject(''))
  const [error, setError] = useState<string | null>(null)
  if (!info) return <Skeleton className="h-48" />
  if (info.projects.length) {
    return (
      <>
        <ul className="flex flex-col gap-1 text-body-sm">
          {info.projects.map((p) => (
            <li key={p.repo} className="flex items-center gap-2">
              <CircleCheck className="size-4 text-success" aria-hidden="true" />
              {p.repo}
              <Badge tone="muted">{p.source === 'file' ? 'daemon file' : 'web page'}</Badge>
            </li>
          ))}
        </ul>
        <Footer nav={nav} />
      </>
    )
  }
  const value = form.agent ? form : { ...form, agent: options[0]?.key ?? '' }
  const submit = () => {
    const problem = projectProblem(value)
    if (problem) return setError(problem)
    save.mutate(projectOf(value), {
      onSuccess: (p) => {
        toast.success(`Added ${p.repo}`)
        nav.next()
      },
      onError: (e) => setError(errorText(e)),
    })
  }
  return (
    <>
      {options.length ? null : (
        <Callout tone="warning">Add a runtime first: a project needs an agent.</Callout>
      )}
      <ProjectFields
        value={value}
        options={options}
        onChange={(next) => {
          setError(null)
          setForm(next)
        }}
      />
      {error ? (
        <p role="alert" className="text-label text-destructive">
          {error}
        </p>
      ) : null}
      <Footer nav={nav} label="Add project and continue" busy={save.isPending} onNext={submit} />
    </>
  )
}

/** The policy as the form holds it. */
function policyForm(view: PolicyView) {
  const e = view.effective
  return {
    guard_enabled: e.guard_enabled,
    max_parallel: e.max_parallel,
    poll_interval: e.poll_interval,
  }
}

/** The stored policy with the form's values, leaving out what the file owns. */
export function policyOf(view: PolicyView, changes: Policy): Policy {
  const next: Policy = { ...view.stored, ...changes }
  for (const key of view.file_keys) delete next[key as keyof Policy]
  return next
}

export function PolicyStep({ nav }: { nav: Nav }) {
  const view = useQuery(policyQuery).data
  const save = useSavePolicy()
  const [form, setForm] = useState<ReturnType<typeof policyForm> | null>(null)
  if (!view) return <Skeleton className="h-48" />
  const value = form ?? policyForm(view)
  const owned = (key: string) => view.file_keys.includes(key)
  const submit = () =>
    save.mutate(policyOf(view, value), {
      onSuccess: () => nav.next(),
      onError: (e) => toast.error('Could not save the policy', errorText(e)),
    })
  return (
    <>
      <div className="flex items-center gap-3 border-b border-border pb-3">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-control">Prompt guard</span>
          <span className="text-label font-normal text-muted-foreground">
            Screen issue and review text for prompt injection before an agent reads it.
          </span>
        </div>
        <Switch
          aria-label="Prompt guard"
          checked={value.guard_enabled}
          disabled={owned('guard_enabled')}
          onCheckedChange={(on) => setForm({ ...value, guard_enabled: on })}
        />
      </div>
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field
          id="policy-parallel"
          label="Tickets at once"
          hint={owned('max_parallel') ? 'Set in the daemon file.' : '1 or 2.'}
        >
          <Select
            value={String(value.max_parallel)}
            disabled={owned('max_parallel')}
            onValueChange={(v) => setForm({ ...value, max_parallel: Number(v) })}
          >
            <SelectTrigger id="policy-parallel" aria-label="Tickets at once">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="1">1</SelectItem>
              <SelectItem value="2">2</SelectItem>
            </SelectContent>
          </Select>
        </Field>
        <Field
          id="policy-poll"
          label="Look for issues every"
          hint={owned('poll_interval') ? 'Set in the daemon file.' : 'At least 10s: 30s, 1m, 5m.'}
        >
          <Input
            id="policy-poll"
            value={value.poll_interval}
            disabled={owned('poll_interval')}
            onChange={(e) => setForm({ ...value, poll_interval: e.target.value })}
          />
        </Field>
      </div>
      <Footer nav={nav} label="Save and continue" busy={save.isPending} onNext={submit} />
    </>
  )
}
