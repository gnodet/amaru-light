import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Check, KeyRound, LoaderCircle, Lock, Plus, Trash2, Wand2 } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { Callout, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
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
import { Field } from '@/features/agents/field'
import { policyOf } from '@/features/setup/steps'
import { SecretDialog } from '@/features/setup/dialogs'
import {
  policyQuery,
  secretsQuery,
  setupQuery,
  useDeleteSecret,
  useSavePolicy,
} from '@/lib/api/config-queries'
import type { Policy, PolicyView } from '@/lib/api/types'
import { relative } from '@/lib/format'

export function FileBadge() {
  return (
    <Badge tone="muted" title="Set in the daemon file; change it there.">
      <Lock aria-hidden="true" />
      daemon file
    </Badge>
  )
}

function Labelled({ owned, children }: { owned: boolean; children: ReactNode }) {
  return (
    <span className="flex items-center gap-2">
      {children}
      {owned ? <FileBadge /> : null}
    </span>
  )
}

type Form = Required<Omit<Policy, 'bot_login' | 'guard_inputs'>> & { bot_login: string }

function formOf(view: PolicyView): Form {
  const e = view.effective
  return {
    poll_interval: e.poll_interval,
    max_parallel: e.max_parallel,
    bot_login: e.bot_login ?? '',
    guard_enabled: e.guard_enabled,
    guard_on_error: e.guard_on_error,
    guard_timeout: e.guard_timeout,
  }
}

/** The form as a policy: an empty bot login means the account gh acts as. */
function changesOf(form: Form): Policy {
  const { bot_login, ...rest } = form
  return bot_login.trim() ? { ...rest, bot_login: bot_login.trim() } : rest
}

function PolicyFields({
  view,
  form,
  set,
}: {
  view: PolicyView
  form: Form
  set: (f: Form) => void
}) {
  const owned = (key: string) => view.file_keys.includes(key)
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field
          id="p-poll"
          label={<Labelled owned={owned('poll_interval')}>Look for issues every</Labelled>}
          hint="At least 10s."
        >
          <Input
            id="p-poll"
            value={form.poll_interval}
            disabled={owned('poll_interval')}
            onChange={(e) => set({ ...form, poll_interval: e.target.value })}
          />
        </Field>
        <Field
          id="p-parallel"
          label={<Labelled owned={owned('max_parallel')}>Tickets at once</Labelled>}
          hint={view.hosts_enabled ? '0 to 4. 0 runs every ticket on a host.' : '1 to 4.'}
        >
          <Select
            value={String(form.max_parallel)}
            disabled={owned('max_parallel')}
            onValueChange={(v) => set({ ...form, max_parallel: Number(v) })}
          >
            <SelectTrigger id="p-parallel" aria-label="Tickets at once">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {view.hosts_enabled ? <SelectItem value="0">0</SelectItem> : null}
              <SelectItem value="1">1</SelectItem>
              <SelectItem value="2">2</SelectItem>
              <SelectItem value="3">3</SelectItem>
              <SelectItem value="4">4</SelectItem>
            </SelectContent>
          </Select>
        </Field>
      </div>
      <Field
        id="p-bot"
        label={<Labelled owned={owned('bot_login')}>Bot login</Labelled>}
        hint="Empty: the account gh acts as."
      >
        <Input
          id="p-bot"
          value={form.bot_login}
          disabled={owned('bot_login')}
          onChange={(e) => set({ ...form, bot_login: e.target.value })}
        />
      </Field>
      <div className="flex items-center gap-3">
        <Labelled owned={owned('guard_enabled')}>
          <span className="text-control">Prompt guard</span>
        </Labelled>
        <Switch
          aria-label="Prompt guard"
          className="ml-auto"
          checked={form.guard_enabled}
          disabled={owned('guard_enabled')}
          onCheckedChange={(on) => set({ ...form, guard_enabled: on })}
        />
      </div>
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field
          id="p-onerror"
          label={<Labelled owned={owned('guard_on_error')}>When the guard fails</Labelled>}
        >
          <Select
            value={form.guard_on_error}
            disabled={owned('guard_on_error')}
            onValueChange={(v) => set({ ...form, guard_on_error: v as Form['guard_on_error'] })}
          >
            <SelectTrigger id="p-onerror" aria-label="When the guard fails">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="block">Block the ticket</SelectItem>
              <SelectItem value="allow">Let the text through</SelectItem>
            </SelectContent>
          </Select>
        </Field>
        <Field
          id="p-gtimeout"
          label={<Labelled owned={owned('guard_timeout')}>Guard timeout</Labelled>}
        >
          <Input
            id="p-gtimeout"
            value={form.guard_timeout}
            disabled={owned('guard_timeout')}
            onChange={(e) => set({ ...form, guard_timeout: e.target.value })}
          />
        </Field>
      </div>
    </div>
  )
}

/** The daemon-wide policy; what the daemon file sets is locked. */
export function PolicyCard() {
  const view = useQuery(policyQuery).data
  const save = useSavePolicy()
  const [form, setForm] = useState<Form | null>(null)
  const submit = () => {
    if (!view || !form) return
    const policy = policyOf(view, changesOf(form))
    if (!form.bot_login.trim()) delete policy.bot_login
    save.mutate(policy, {
      onSuccess: () => {
        toast.success('Policy saved')
        setForm(null)
      },
      onError: (e) => toast.error('Could not save the policy', errorText(e)),
    })
  }
  return (
    <Card>
      <CardHeader>
        <CardTitle>Daemon policy</CardTitle>
        <CardDescription>
          Applies from the next round, without a restart. Keys the daemon file sets are locked.
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {view ? (
          <>
            <PolicyFields view={view} form={form ?? formOf(view)} set={setForm} />
            <div className="flex justify-end gap-2">
              {form ? <Button onClick={() => setForm(null)}>Discard</Button> : null}
              <Button variant="primary" disabled={!form || save.isPending} onClick={submit}>
                {save.isPending ? <LoaderCircle className="animate-spin" /> : <Check />}
                Save
              </Button>
            </div>
          </>
        ) : (
          <Skeleton className="h-48" />
        )}
      </CardContent>
    </Card>
  )
}

/** Stored secrets by name, and the usual ones not set yet. */
export function SecretsCard() {
  const data = useQuery(secretsQuery).data
  const remove = useDeleteSecret()
  const [editing, setEditing] = useState<string | null>(null)
  const [adding, setAdding] = useState(false)
  const stored = new Set(data?.secrets.map((s) => s.name))
  const missing = data?.suggested.filter((s) => !stored.has(s.name) && !s.in_env) ?? []
  return (
    <Card>
      <CardHeader className="flex flex-row items-start gap-3">
        <div className="flex flex-1 flex-col gap-1.5">
          <CardTitle>Secrets</CardTitle>
          <CardDescription>
            Given to every process Amaru starts as environment variables. Values are never shown.
          </CardDescription>
        </div>
        <Button size="sm" onClick={() => setAdding(true)}>
          <Plus />
          Add secret
        </Button>
      </CardHeader>
      <CardContent>
        {!data ? (
          <Skeleton className="h-24" />
        ) : (
          <ul className="flex flex-col divide-y divide-border">
            {data.secrets.map((s) => (
              <li key={s.name} className="flex flex-wrap items-center gap-2 py-2.5">
                <div className="flex min-w-0 flex-1 flex-col">
                  <code className="text-code">{s.name}</code>
                  <span className="text-label font-normal text-muted-foreground">
                    set {relative(s.set_at)}
                  </span>
                </div>
                {s.from_env ? (
                  <Badge tone="warning" title="The daemon's environment sets it and wins.">
                    in environment
                  </Badge>
                ) : null}
                <Button size="sm" variant="ghost" onClick={() => setEditing(s.name)}>
                  <KeyRound />
                  Replace
                </Button>
                <Confirm
                  title={`Delete ${s.name}?`}
                  description="Processes started from now on no longer get it."
                  confirm="Delete"
                  destructive
                  onConfirm={() =>
                    remove.mutate(s.name, {
                      onError: (e) => toast.error(`Could not delete ${s.name}`, errorText(e)),
                    })
                  }
                  trigger={
                    <Button size="icon-sm" variant="ghost" aria-label={`Delete ${s.name}`}>
                      <Trash2 />
                    </Button>
                  }
                />
              </li>
            ))}
            {missing.map((s) => (
              <li key={s.name} className="flex items-center gap-2 py-2.5">
                <div className="flex min-w-0 flex-1 flex-col">
                  <code className="text-code text-muted-foreground">{s.name}</code>
                  <span className="text-label font-normal text-muted-foreground">
                    Suggested · not set
                  </span>
                </div>
                <Button size="sm" onClick={() => setEditing(s.name)}>
                  <Plus />
                  Set
                </Button>
              </li>
            ))}
          </ul>
        )}
        {editing ? (
          <SecretDialog
            key={editing}
            open
            name={editing}
            inEnv={data?.secrets.find((s) => s.name === editing)?.from_env ?? false}
            onOpenChange={(open) => (open ? null : setEditing(null))}
          />
        ) : null}
        <SecretDialog open={adding} onOpenChange={setAdding} />
      </CardContent>
    </Card>
  )
}

/** Where the settings live, what replaced them, and the way back to the setup. */
export function SourcesCard() {
  const setup = useQuery(setupQuery).data
  if (!setup) return null
  return (
    <Card>
      <CardHeader>
        <CardTitle>Where settings live</CardTitle>
        <CardDescription>
          {setup.file ? (
            <>
              Daemon file <code className="text-code">{setup.file}</code>; everything else is stored
              in <code className="text-code">{setup.state_dir}</code>.
            </>
          ) : (
            <>
              No daemon file: everything is stored in{' '}
              <code className="text-code">{setup.state_dir}</code>.
            </>
          )}
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        {setup.overridden.length ? (
          <p className="text-body-sm text-muted-foreground">
            Set by the environment: {setup.overridden.join(', ')}.
          </p>
        ) : null}
        {setup.problems.map((p) => (
          <Callout key={p} tone="warning" title="Left out">
            {p}
          </Callout>
        ))}
        <div>
          <Button size="sm" asChild>
            <Link to="/setup">
              <Wand2 />
              Open the setup
            </Link>
          </Button>
        </div>
      </CardContent>
    </Card>
  )
}
