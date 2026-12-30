import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  Check,
  Download,
  FileDown,
  KeyRound,
  LoaderCircle,
  Plus,
  Trash2,
  Wand2,
} from 'lucide-react'
import { useState } from 'react'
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
import { GuardInputs } from '@/features/setup/guard-inputs'
import { SecretDialog } from '@/features/setup/dialogs'
import {
  policyQuery,
  secretsQuery,
  setupQuery,
  useDeleteSecret,
  useExportConfig,
  useSavePolicy,
} from '@/lib/api/config-queries'
import { infoQuery } from '@/lib/api/queries'
import type { Policy, PolicyChanges, PolicyView } from '@/lib/api/types'
import { relative } from '@/lib/format'
import { importedText } from '@/lib/settings'

type Form = Required<Omit<Policy, 'bot_login' | 'timezone'>> & { bot_login: string }

function formOf(view: PolicyView): Form {
  const e = view.effective
  return {
    poll_interval: e.poll_interval,
    max_parallel: e.max_parallel,
    paused: e.paused,
    bot_login: e.bot_login ?? '',
    guard_enabled: e.guard_enabled,
    guard_inputs: e.guard_inputs,
    guard_on_error: e.guard_on_error,
    guard_timeout: e.guard_timeout,
  }
}

/** The edits as a change: an empty bot login means the account gh acts as. */
function changesOf({ bot_login, ...edits }: Partial<Form>): PolicyChanges {
  return bot_login === undefined ? edits : { ...edits, bot_login: bot_login.trim() || null }
}

function PolicyFields({
  form,
  set,
  hostsEnabled,
  finishing,
}: {
  form: Form
  set: (edit: Partial<Form>) => void
  hostsEnabled: boolean
  finishing: number
}) {
  const atZero = hostsEnabled
    ? `0 to 4. 0 takes no new ticket here: the tickets already here finish, new ones go to a host.${
        finishing ? ` Here now: ${finishing}.` : ''
      }`
    : '1 to 4.'
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field id="p-poll" label="Look for issues every" hint="At least 10s.">
          <Input
            id="p-poll"
            value={form.poll_interval}
            onChange={(e) => set({ poll_interval: e.target.value })}
          />
        </Field>
        <Field id="p-parallel" label="Tickets at once" hint={atZero}>
          <Select
            value={String(form.max_parallel)}
            onValueChange={(v) => set({ max_parallel: Number(v) })}
          >
            <SelectTrigger id="p-parallel" aria-label="Tickets at once">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {hostsEnabled ? <SelectItem value="0">0</SelectItem> : null}
              <SelectItem value="1">1</SelectItem>
              <SelectItem value="2">2</SelectItem>
              <SelectItem value="3">3</SelectItem>
              <SelectItem value="4">4</SelectItem>
            </SelectContent>
          </Select>
        </Field>
      </div>
      <div className="flex flex-col gap-1">
        <div className="flex items-center gap-3">
          <span className="text-control">Pause</span>
          <Switch
            aria-label="Pause"
            className="ml-auto"
            checked={form.paused}
            onCheckedChange={(on) => set({ paused: on })}
          />
        </div>
        <p className="text-label font-normal text-muted-foreground">
          Start no step on any machine. Running steps end, and each ticket stops at its next step.
        </p>
      </div>
      <Field id="p-bot" label="Bot login" hint="Empty: the account gh acts as.">
        <Input
          id="p-bot"
          value={form.bot_login}
          onChange={(e) => set({ bot_login: e.target.value })}
        />
      </Field>
      <div className="flex items-center gap-3">
        <span className="text-control">Prompt guard</span>
        <Switch
          aria-label="Prompt guard"
          className="ml-auto"
          checked={form.guard_enabled}
          onCheckedChange={(on) => set({ guard_enabled: on })}
        />
      </div>
      <Field id="p-inputs" label="Screen">
        <GuardInputs
          id="p-inputs"
          value={form.guard_inputs}
          disabled={!form.guard_enabled}
          onChange={(guard_inputs) => set({ guard_inputs })}
        />
      </Field>
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field id="p-onerror" label="When the guard fails">
          <Select
            value={form.guard_on_error}
            onValueChange={(v) => set({ guard_on_error: v as Form['guard_on_error'] })}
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
        <Field id="p-gtimeout" label="Guard timeout">
          <Input
            id="p-gtimeout"
            value={form.guard_timeout}
            onChange={(e) => set({ guard_timeout: e.target.value })}
          />
        </Field>
      </div>
    </div>
  )
}

/** The daemon-wide policy. */
export function PolicyCard() {
  const view = useQuery(policyQuery).data
  const save = useSavePolicy()
  // Only what was edited, so that a save does not undo a change made elsewhere.
  const [edits, setEdits] = useState<Partial<Form> | null>(null)
  const submit = () => {
    if (!edits) return
    save.mutate(changesOf(edits), {
      onSuccess: () => {
        toast.success('Policy saved')
        setEdits(null)
      },
      onError: (e) => toast.error('Could not save the policy', errorText(e)),
    })
  }
  return (
    <Card>
      <CardHeader>
        <CardTitle>Daemon policy</CardTitle>
        <CardDescription>Applies from the next round, without a restart.</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {view ? (
          <>
            <PolicyFields
              form={{ ...formOf(view), ...edits }}
              set={(edit) => setEdits({ ...edits, ...edit })}
              hostsEnabled={view.hosts_enabled}
              finishing={view.finishing}
            />
            <div className="flex justify-end gap-2">
              {edits ? <Button onClick={() => setEdits(null)}>Discard</Button> : null}
              <Button variant="primary" disabled={!edits || save.isPending} onClick={submit}>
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

/** Download the runtimes, projects and policy as a file `amaru config apply` reads. */
function ExportButton() {
  const download = useExportConfig()
  return (
    <Button
      size="sm"
      disabled={download.isPending}
      onClick={() =>
        download.mutate(undefined, {
          onError: (e) => toast.error('Could not export the settings', errorText(e)),
        })
      }
    >
      {download.isPending ? <LoaderCircle className="animate-spin" /> : <Download />}
      Export settings
    </Button>
  )
}

/** Shown while the daemon file still declares what now lives in the database. */
export function ImportedBanner() {
  const sources = useQuery(infoQuery).data?.sources
  if (!sources?.declared.length) return null
  return (
    <Callout
      tone="warning"
      icon={FileDown}
      title={importedText(sources.declared.length, sources.file)}
    >
      <div className="flex flex-col items-start gap-3">
        <span>
          The daemon no longer reads them from the file, and the next release refuses a file that
          has them: {sources.declared.join(', ')}. The export has the same settings, for{' '}
          <code className="text-code">amaru config apply</code>.
        </span>
        <ExportButton />
      </div>
    </Callout>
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
              The daemon file <code className="text-code">{setup.file}</code> says how the daemon
              starts. Runtimes, projects and the policy are stored in{' '}
              <code className="text-code">{setup.state_dir}</code>.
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
          <Callout key={p} tone="warning" title="Needs a look">
            {p}
          </Callout>
        ))}
        <div className="flex flex-wrap gap-2">
          <ExportButton />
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
