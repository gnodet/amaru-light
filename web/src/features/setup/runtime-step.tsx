import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Download, LoaderCircle, LogIn } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Input } from '@/components/ui/input'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { CodeInput } from '@/features/agents/account-wizard'
import { Field } from '@/features/agents/field'
import { Session } from '@/features/agents/session'
import { FileBadge } from '@/features/settings/config-cards'
import { useSaveRuntime } from '@/lib/api/config-queries'
import {
  useAccounts,
  accountStatusQuery,
  installQuery,
  keys,
  loginQuery,
  runtimesQuery,
  useInstall,
  useLogin,
} from '@/lib/api/queries'
import type { Account, AccountIdentity, Runtime } from '@/lib/api/types'
import { identityLine } from '@/lib/agents'
import {
  defaultOption,
  isRuntimeName,
  optionDetail,
  runtimeOptions,
  type RuntimeOption,
} from '@/lib/setup'
import { cn } from '@/lib/utils'
import { Footer, type Nav } from './steps'

/** Arguments typed on one line, split at spaces. */
const words = (text: string) => text.split(/\s+/).filter(Boolean)

/** Call `refresh` once a command that was running has ended. */
function useWhenEnded(running: boolean | undefined, refresh: () => void) {
  const was = useRef(running)
  useEffect(() => {
    const ended = was.current && !running
    was.current = running
    if (!ended) return undefined
    const timer = setTimeout(refresh, 1000)
    return () => clearTimeout(timer)
  }, [running, refresh])
}

/** The default sign-in of a runtime, once the runtime exists. */
function useDefaultAccount(o: RuntimeOption): Account | undefined {
  const accounts = useAccounts().data ?? []
  return accounts.find((a) => a.builtin && a.runtime === o.name && !a.error)
}

function useSignedIn(o: RuntimeOption): boolean | null {
  const account = useDefaultAccount(o)
  const status = useQuery(accountStatusQuery(account?.id ?? '', Boolean(account) && o.installed))
  return account ? (status.data?.signed_in ?? null) : null
}

function InstallButton({ runtime: r }: { runtime: Runtime }) {
  const client = useQueryClient()
  const initial = r.install ? { view: r.install, diagnosis: r.diagnosis } : null
  const result = useQuery(installQuery(r.name, initial)).data
  const install = useInstall(r.name)
  const running = result?.view.running ?? false
  useWhenEnded(running, () => void client.invalidateQueries({ queryKey: keys.runtimes }))
  return (
    <Button
      variant="outline"
      disabled={install.isPending || running || !r.install_command}
      onClick={(e) => {
        e.stopPropagation()
        install.mutate('', {
          onError: (err) => toast.error(`Could not install ${r.name}`, errorText(err)),
        })
      }}
    >
      {running || install.isPending ? <LoaderCircle className="animate-spin" /> : <Download />}
      {running ? 'Installing…' : 'Install'}
    </Button>
  )
}

/** The output of an install, under the option it belongs to. */
function InstallOutput({ runtime: r }: { runtime: Runtime }) {
  const initial = r.install ? { view: r.install, diagnosis: r.diagnosis } : null
  const result = useQuery(installQuery(r.name, initial)).data
  const install = useInstall(r.name)
  if (!result || (!result.view.running && r.installed)) return null
  return (
    <Session
      title="Installing"
      view={result.view}
      stopping={install.isPending}
      onStop={() => install.mutate('/cancel')}
    />
  )
}

function OptionTile({
  option: o,
  runtime,
  selected,
  onSelect,
}: {
  option: RuntimeOption
  runtime: Runtime
  selected: boolean
  onSelect: () => void
}) {
  const signedIn = useSignedIn(o)
  const ready = o.installed && signedIn === true
  return (
    <div className="flex flex-col gap-2">
      <label
        className={cn(
          'flex cursor-pointer items-center gap-3.5 rounded-md border p-3.5 transition-colors has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-ring',
          selected
            ? 'border-2 border-primary bg-accent'
            : 'border-border bg-card hover:bg-secondary',
        )}
      >
        <input
          type="radio"
          name="setup-runtime"
          className="sr-only"
          checked={selected}
          onChange={onSelect}
        />
        <span
          className={cn(
            'size-[1.125rem] shrink-0 rounded-full bg-card',
            selected ? 'border-[5px] border-primary' : 'border border-input',
          )}
          aria-hidden="true"
        />
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="flex flex-wrap items-center gap-2">
            <span className="text-body font-semibold">{o.label}</span>
            <code className="text-code text-muted-foreground">{o.command}</code>
            {o.source === 'file' ? <FileBadge /> : null}
          </span>
          <span className="text-label font-normal break-words text-muted-foreground">
            {optionDetail(o, signedIn)}
          </span>
        </div>
        {!o.installed ? (
          <InstallButton runtime={runtime} />
        ) : selected && ready ? (
          <Badge tone="success">Ready</Badge>
        ) : (
          <Badge tone="muted">Installed</Badge>
        )}
      </label>
      <InstallOutput runtime={runtime} />
    </div>
  )
}

function SignInBox({ account: a, option: o }: { account: Account; option: RuntimeOption }) {
  const client = useQueryClient()
  const status = useQuery(accountStatusQuery(a.id, o.installed))
  const view = useQuery(loginQuery(a.id, a.login)).data
  const login = useLogin(a.id)
  useWhenEnded(view?.running, () => {
    void status.refetch()
    void client.invalidateQueries({ queryKey: keys.accounts })
  })
  const signedIn = status.data?.signed_in
  const busy = login.isPending || view?.running === true
  return (
    <>
      <div className="flex items-center gap-3">
        <AccountTexts label={o.label} identity={signedIn ? a.identity : null} />
        {signedIn === true ? (
          <Badge tone="success">Signed in</Badge>
        ) : signedIn === false ? (
          <Badge tone="warning">Signed out</Badge>
        ) : null}
        {a.login_command ? (
          <Button
            variant={signedIn ? 'outline' : 'primary'}
            disabled={!o.installed || busy}
            onClick={() =>
              login.mutate(
                { path: '' },
                { onError: (e) => toast.error('Could not start the sign-in', errorText(e)) },
              )
            }
          >
            <LogIn />
            {signedIn ? 'Sign in again' : 'Sign in'}
          </Button>
        ) : null}
      </div>
      {view ? (
        <Session
          title="Signing in"
          view={view}
          stopping={login.isPending}
          onStop={() => login.mutate({ path: '/cancel' })}
        >
          {view.running ? <CodeInput id={a.id} /> : null}
        </Session>
      ) : null}
    </>
  )
}

function AccountTexts({ label, identity }: { label: string; identity?: AccountIdentity | null }) {
  const who = identityLine(identity)
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-0.5">
      <span className="text-body-sm font-semibold">Account: default</span>
      {who ? (
        <span className="text-body-sm break-all">
          <span className="sr-only">Signed in as </span>
          {who}
        </span>
      ) : null}
      <span className="text-label font-normal text-muted-foreground">
        {label}'s own sign-in on this machine. Add named accounts on the Agents page to keep work
        and personal usage apart.
      </span>
    </div>
  )
}

/** The selected runtime's sign-in; before the runtime exists, saving it comes first. */
function AccountBox({ option: o, onSave }: { option: RuntimeOption; onSave: () => void }) {
  const account = useDefaultAccount(o)
  return (
    <div className="flex flex-col gap-2.5 rounded-md bg-muted p-4">
      {account ? (
        <SignInBox account={account} option={o} />
      ) : (
        <div className="flex items-center gap-3">
          <AccountTexts label={o.label} />
          <Button variant="outline" disabled={!o.installed} onClick={onSave}>
            <LogIn />
            Save to sign in
          </Button>
        </div>
      )}
    </div>
  )
}

/** Name and extra arguments of the selected runtime, and saving it. */
function RuntimeForm({ option: o, nav }: { option: RuntimeOption; nav: Nav }) {
  const create = useSaveRuntime()
  const update = useSaveRuntime(o.source === 'web' ? o.name : undefined)
  const [name, setName] = useState(o.name)
  const [args, setArgs] = useState(o.args.join(' '))
  const [error, setError] = useState<string | null>(null)
  const busy = create.isPending || update.isPending
  const save = (then: () => void) => {
    setError(null)
    if (o.source === 'file') return then()
    const spec = { driver: o.driver, args: words(args) }
    if (o.source === 'web') {
      if (words(args).join(' ') === o.args.join(' ')) return then()
      return update.mutate(
        { ...spec, command: o.command },
        { onSuccess: then, onError: (e) => setError(errorText(e)) },
      )
    }
    if (!isRuntimeName(name)) {
      return setError('A name is lowercase letters, digits, - and _, starting with a letter.')
    }
    create.mutate(
      { ...spec, name: name.trim() },
      {
        onSuccess: () => {
          toast.success(`Saved ${name.trim()}`)
          then()
        },
        onError: (e) => setError(errorText(e)),
      },
    )
  }
  return (
    <>
      <AccountBox option={o} onSave={() => save(() => undefined)} />
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field
          id="runtime-name"
          label="Runtime name"
          hint="Projects and profiles refer to it by this name."
        >
          <Input
            id="runtime-name"
            value={name}
            disabled={o.source !== 'none'}
            onChange={(e) => setName(e.target.value)}
          />
        </Field>
        <Field
          id="runtime-args"
          label={
            <span className="flex items-center gap-2">
              Extra arguments {o.source === 'file' ? <FileBadge /> : null}
            </span>
          }
          hint="The agent runs unattended in its own worktree."
        >
          <Input
            id="runtime-args"
            className="font-mono"
            value={args}
            disabled={o.source === 'file'}
            onChange={(e) => setArgs(e.target.value)}
          />
        </Field>
      </div>
      {error ? (
        <p role="alert" className="text-label text-destructive">
          {error}
        </p>
      ) : null}
      <Footer
        nav={nav}
        label="Save runtime and continue"
        busy={busy}
        onNext={() => save(nav.next)}
      />
    </>
  )
}

export function RuntimeStep({ nav }: { nav: Nav }) {
  const runtimes = useQuery(runtimesQuery).data
  const [picked, setPicked] = useState<string | null>(null)
  if (!runtimes) return <Skeleton className="h-64" />
  const options = runtimeOptions(runtimes)
  const all = [...runtimes.configured, ...runtimes.available]
  const name = picked ?? defaultOption(options)
  const selected = options.find((o) => o.name === name)
  return (
    <>
      <div role="radiogroup" aria-label="Agent CLI" className="flex flex-col gap-2.5">
        {options.map((o) => {
          const runtime = all.find((r) => r.name === o.name)
          return runtime ? (
            <OptionTile
              key={o.name}
              option={o}
              runtime={runtime}
              selected={o.name === name}
              onSelect={() => setPicked(o.name)}
            />
          ) : null
        })}
      </div>
      {selected ? (
        <RuntimeForm key={`${selected.name}-${selected.source}`} option={selected} nav={nav} />
      ) : (
        <Footer nav={nav} />
      )}
    </>
  )
}
