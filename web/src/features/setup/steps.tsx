import { useQuery } from '@tanstack/react-query'
import { ArrowLeft, ArrowRight, Info, LoaderCircle, RefreshCw } from 'lucide-react'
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
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { Field } from '@/features/agents/field'
import { FileBadge } from '@/features/settings/config-cards'
import {
  checksQuery,
  policyQuery,
  secretsQuery,
  setupQuery,
  useSavePolicy,
  useSaveProject,
  useSetSecret,
} from '@/lib/api/config-queries'
import { infoQuery } from '@/lib/api/queries'
import type { CheckStatus, Policy, PolicyView, SetupCheck } from '@/lib/api/types'
import { projectOf, projectProblem } from '@/lib/setup'
import { emptyProject, ProjectFields } from './project-form'

/** Where a step's footer leads: back, and on once the step is done. */
export interface Nav {
  back?: () => void
  next: () => void
}

/** Back (ghost, arrow left) and the step's action (primary, arrow right). */
export function Footer({
  nav,
  label = 'Continue',
  icon = <ArrowRight />,
  busy = false,
  onNext,
  extra,
}: {
  nav: Nav
  label?: string
  icon?: ReactNode
  busy?: boolean
  onNext?: () => void
  extra?: ReactNode
}) {
  return (
    <div className="flex items-center gap-2 pt-2">
      {nav.back ? (
        <Button variant="ghost" onClick={nav.back}>
          <ArrowLeft />
          Back
        </Button>
      ) : null}
      {extra}
      <Button variant="primary" className="ml-auto" disabled={busy} onClick={onNext ?? nav.next}>
        {busy ? <LoaderCircle className="animate-spin" /> : icon}
        {label}
      </Button>
    </div>
  )
}

const STATUS: Record<
  CheckStatus,
  { tone: 'success' | 'warning' | 'destructive' | 'muted'; text: string }
> = {
  ok: { tone: 'success', text: 'Ok' },
  warn: { tone: 'warning', text: 'Look' },
  fail: { tone: 'destructive', text: 'Fails' },
  off: { tone: 'muted', text: 'Off' },
}

function CheckRow({
  label,
  detail,
  status,
}: {
  label: string
  detail: string
  status: CheckStatus
}) {
  const s = STATUS[status]
  return (
    <li className="flex items-center gap-3 border-b border-border py-2.5 last:border-b-0">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-body-sm font-medium">{label}</span>
        <span className="font-mono text-code break-words text-muted-foreground">{detail}</span>
      </div>
      <Badge tone={s.tone}>{s.text}</Badge>
    </li>
  )
}

export function CheckList({ checks, children }: { checks: SetupCheck[]; children?: ReactNode }) {
  return (
    <ul className="flex flex-col">
      {checks.map((c, i) => (
        <CheckRow key={`${c.id}-${i}`} label={c.label} detail={c.detail} status={c.status} />
      ))}
      {children}
    </ul>
  )
}

export function CheckStep({ nav }: { nav: Nav }) {
  const checks = useQuery(checksQuery)
  const setup = useQuery(setupQuery).data
  return (
    <>
      {checks.data ? (
        <CheckList checks={checks.data.checks}>
          {setup ? (
            <CheckRow
              label="State directory"
              detail={`${setup.state_dir} · amaru.db`}
              status="ok"
            />
          ) : null}
        </CheckList>
      ) : checks.error ? (
        <Callout tone="destructive">{errorText(checks.error)}</Callout>
      ) : (
        <Skeleton className="h-48" />
      )}
      <Footer
        nav={nav}
        extra={
          <Button
            variant="outline"
            disabled={checks.isFetching}
            onClick={() => void checks.refetch()}
          >
            <RefreshCw className={checks.isFetching ? 'animate-spin' : undefined} />
            Run checks again
          </Button>
        }
      />
    </>
  )
}

/** The policy with `changes`, leaving out what the daemon file owns. */
export function policyOf(view: PolicyView, changes: Policy): Policy {
  const next: Policy = { ...view.stored, ...changes }
  for (const key of view.file_keys) delete next[key as keyof Policy]
  return next
}

/** The account gh acts as, from the checks, and whether it matches the bot login. */
function Account({ check, loading }: { check: SetupCheck | undefined; loading: boolean }) {
  const ok = check?.status === 'ok'
  if (!check && loading) {
    return (
      <div className="flex items-center gap-2 rounded-md bg-muted p-3.5 text-body-sm text-muted-foreground">
        <LoaderCircle className="size-4 animate-spin" aria-hidden="true" />
        Asking gh which account it acts as…
      </div>
    )
  }
  return (
    <div className="flex items-center gap-3 rounded-md bg-muted p-3.5">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-body-sm font-semibold">
          {ok ? `Acts as ${check.detail}` : 'Not verified yet'}
        </span>
        <span className="text-label font-normal text-muted-foreground">
          {ok
            ? 'Bot login is taken from the account. Set it only to override.'
            : (check?.detail ??
              'Save a token, or sign gh in on the daemon host, then check again.')}
        </span>
      </div>
      {check ? <Badge tone={ok ? 'success' : 'warning'}>{ok ? 'Verified' : 'Look'}</Badge> : null}
    </div>
  )
}

export function GithubStep({ nav }: { nav: Nav }) {
  const secrets = useQuery(secretsQuery).data
  const view = useQuery(policyQuery).data
  const checks = useQuery(checksQuery)
  const setSecret = useSetSecret()
  const savePolicy = useSavePolicy()
  const [token, setToken] = useState('')
  const [bot, setBot] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const inEnv = secrets?.suggested.find((s) => s.name === 'GH_TOKEN')?.in_env ?? false
  const stored = secrets?.secrets.some((s) => s.name === 'GH_TOKEN') ?? false
  const botOwned = view?.file_keys.includes('bot_login') ?? false
  const botValue = bot ?? view?.stored.bot_login ?? ''
  const save = async () => {
    setBusy(true)
    try {
      if (token.trim()) await setSecret.mutateAsync({ name: 'GH_TOKEN', value: token })
      if (view && bot !== null && !botOwned) {
        const policy = policyOf(view, { bot_login: bot.trim() })
        if (!bot.trim()) delete policy.bot_login
        await savePolicy.mutateAsync(policy)
      }
      setToken('')
      await checks.refetch()
      nav.next()
    } catch (e) {
      toast.error('Could not save', errorText(e))
    } finally {
      setBusy(false)
    }
  }
  return (
    <>
      <Callout
        tone="info"
        icon={Info}
        title={
          inEnv
            ? "GH_TOKEN comes from the daemon's environment"
            : "Use a token, or gh's own sign-in"
        }
      >
        {inEnv
          ? 'gh uses it, and it wins over a stored token.'
          : "Leave the token empty when gh is already signed in on the daemon host or the daemon's environment sets GH_TOKEN."}
      </Callout>
      <Field
        id="setup-token"
        label="Token (GH_TOKEN)"
        hint="Stored as the secret GH_TOKEN and given to gh. Never shown again. A GH_TOKEN in the daemon's environment wins."
      >
        <Input
          id="setup-token"
          type="password"
          autoComplete="off"
          value={token}
          placeholder={stored ? '•••••••••••••••• (stored)' : 'ghp_…'}
          onChange={(e) => setToken(e.target.value)}
        />
      </Field>
      <Account
        loading={checks.isFetching}
        check={
          checks.data?.checks.find((c) => c.id === 'bot') ??
          checks.data?.checks.find((c) => c.id === 'github')
        }
      />
      <Field
        id="setup-bot"
        label={
          <span className="flex items-center gap-2">
            Bot login {botOwned ? <FileBadge /> : null}
          </span>
        }
        hint="Review comments by this account are ignored."
      >
        <Input
          id="setup-bot"
          value={botOwned ? (view?.effective.bot_login ?? '') : botValue}
          disabled={botOwned}
          placeholder="amaru-bot"
          onChange={(e) => setBot(e.target.value)}
        />
      </Field>
      <Footer nav={nav} label="Save token and continue" busy={busy} onNext={() => void save()} />
    </>
  )
}

export function ProjectStep({ nav }: { nav: Nav }) {
  const info = useQuery(infoQuery).data
  const checks = useQuery(checksQuery).data?.checks ?? []
  const account = checks.find((c) => c.id === 'bot' && c.status === 'ok')?.detail ?? null
  const save = useSaveProject()
  const options = info?.agent_options ?? []
  const [form, setForm] = useState(() => emptyProject(''))
  const [error, setError] = useState<string | null>(null)
  if (!info) return <Skeleton className="h-48" />
  if (info.projects.length) {
    return (
      <>
        <ul className="flex flex-col">
          {info.projects.map((p) => (
            <CheckRow
              key={p.repo}
              label={p.repo}
              detail={`${p.base_branch} · ${p.source === 'file' ? 'daemon file' : 'web page'}`}
              status="ok"
            />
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
        bot={info.bot_login ?? account}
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

type PolicyForm = Required<
  Pick<
    Policy,
    'guard_enabled' | 'guard_inputs' | 'guard_on_error' | 'max_parallel' | 'poll_interval'
  >
>

function policyForm(view: PolicyView): PolicyForm {
  const e = view.effective
  return {
    guard_enabled: e.guard_enabled,
    guard_inputs: e.guard_inputs,
    guard_on_error: e.guard_on_error,
    max_parallel: e.max_parallel,
    poll_interval: e.poll_interval,
  }
}

/** A field label with the daemon-file badge when the file owns the key. */
function Owned({ owned, children }: { owned: boolean; children: ReactNode }) {
  return (
    <span className="flex items-center gap-2">
      {children}
      {owned ? <FileBadge /> : null}
    </span>
  )
}

export function PolicyStep({ nav }: { nav: Nav }) {
  const view = useQuery(policyQuery).data
  const save = useSavePolicy()
  const [form, setForm] = useState<PolicyForm | null>(null)
  if (!view) return <Skeleton className="h-48" />
  const value = form ?? policyForm(view)
  const owned = (key: string) => view.file_keys.includes(key)
  const set = (next: Partial<PolicyForm>) => setForm({ ...value, ...next })
  const submit = () =>
    save.mutate(policyOf(view, value), {
      onSuccess: () => nav.next(),
      onError: (e) => toast.error('Could not save the policy', errorText(e)),
    })
  return (
    <>
      <div className="flex items-center gap-3 border-b border-border pb-3">
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <Owned owned={owned('guard_enabled')}>
            <span className="text-body-sm font-medium">Prompt guard</span>
          </Owned>
          <span className="text-label font-normal text-muted-foreground">
            Screen issue and review text for prompt injection before an agent reads it.
          </span>
        </div>
        <Switch
          aria-label="Prompt guard"
          checked={value.guard_enabled}
          disabled={owned('guard_enabled')}
          onCheckedChange={(on) => set({ guard_enabled: on })}
        />
      </div>
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field id="policy-inputs" label={<Owned owned={owned('guard_inputs')}>Screen</Owned>}>
          <ToggleGroup
            id="policy-inputs"
            type="multiple"
            aria-label="Screen"
            className="justify-start"
            value={value.guard_inputs}
            disabled={owned('guard_inputs') || !value.guard_enabled}
            onValueChange={(inputs) => set({ guard_inputs: inputs })}
          >
            <ToggleGroupItem variant="outline" value="issue">
              Issues
            </ToggleGroupItem>
            <ToggleGroupItem variant="outline" value="review">
              Reviews
            </ToggleGroupItem>
            <ToggleGroupItem variant="outline" value="checks">
              Check output
            </ToggleGroupItem>
          </ToggleGroup>
        </Field>
        <Field
          id="policy-onerror"
          label={<Owned owned={owned('guard_on_error')}>When the guard fails</Owned>}
        >
          <Select
            value={value.guard_on_error}
            disabled={owned('guard_on_error') || !value.guard_enabled}
            onValueChange={(v) => set({ guard_on_error: v as PolicyForm['guard_on_error'] })}
          >
            <SelectTrigger id="policy-onerror" aria-label="When the guard fails">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="block">Block the ticket</SelectItem>
              <SelectItem value="allow">Let the text through</SelectItem>
            </SelectContent>
          </Select>
        </Field>
      </div>
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field
          id="policy-parallel"
          label={<Owned owned={owned('max_parallel')}>Tickets at once</Owned>}
          hint="1 to 4."
        >
          <Select
            value={String(value.max_parallel)}
            disabled={owned('max_parallel')}
            onValueChange={(v) => set({ max_parallel: Number(v) })}
          >
            <SelectTrigger id="policy-parallel" aria-label="Tickets at once">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="1">1</SelectItem>
              <SelectItem value="2">2</SelectItem>
              <SelectItem value="3">3</SelectItem>
              <SelectItem value="4">4</SelectItem>
            </SelectContent>
          </Select>
        </Field>
        <Field
          id="policy-poll"
          label={<Owned owned={owned('poll_interval')}>Look for issues every</Owned>}
          hint="At least 10s."
        >
          <Input
            id="policy-poll"
            value={value.poll_interval}
            disabled={owned('poll_interval')}
            onChange={(e) => set({ poll_interval: e.target.value })}
          />
        </Field>
      </div>
      <Footer nav={nav} label="Save and continue" busy={save.isPending} onNext={submit} />
    </>
  )
}
