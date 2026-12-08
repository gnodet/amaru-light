import { useForm } from '@tanstack/react-form'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  CircleCheck,
  CircleHelp,
  CircleX,
  KeyRound,
  LoaderCircle,
  LogIn,
  LogOut,
  Pencil,
  RefreshCw,
  Send,
  Trash2,
} from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { Callout, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { toast } from '@/components/ui/toast'
import {
  accountStatusQuery,
  keys,
  loginQuery,
  useDeleteAccount,
  useLogin,
  useLogout,
  useRenameAccount,
} from '@/lib/api/queries'
import type { Account } from '@/lib/api/types'
import { Session } from './session'

function StatusBadge({ account, installed }: { account: Account; installed: boolean }) {
  const status = useQuery(accountStatusQuery(account.id, installed))
  if (status.isFetching) {
    return (
      <Badge tone="muted">
        <LoaderCircle className="animate-spin" aria-hidden="true" />
        checking…
      </Badge>
    )
  }
  const signed = status.data?.signed_in
  if (signed === true) {
    return (
      <Badge tone="success">
        <CircleCheck aria-hidden="true" />
        signed in
      </Badge>
    )
  }
  if (signed === false) {
    return (
      <Badge tone="warning">
        <CircleX aria-hidden="true" />
        signed out
      </Badge>
    )
  }
  return (
    <Badge tone="muted">
      <CircleHelp aria-hidden="true" />
      {status.data?.detail.includes('not installed') ? 'runtime not installed' : 'unknown'}
    </Badge>
  )
}

export function CodeInput({ id }: { id: string }) {
  const login = useLogin(id)
  const [text, setText] = useState('')
  return (
    <form
      className="flex gap-2"
      onSubmit={(e) => {
        e.preventDefault()
        login.mutate(
          { path: '/input', body: { text } },
          {
            onSuccess: () => setText(''),
            onError: (err) => toast.error('Could not send the input', errorText(err)),
          },
        )
      }}
    >
      <Input
        value={text}
        onChange={(e) => setText(e.target.value)}
        placeholder="Paste the code here if the CLI asks for one"
        aria-label="Input for the sign-in"
        autoComplete="off"
        className="font-mono"
      />
      <Button type="submit" disabled={login.isPending || !text}>
        <Send />
        Send
      </Button>
    </form>
  )
}

function KeyForm({ account, onClose }: { account: Account; onClose: () => void }) {
  const login = useLogin(account.id)
  const form = useForm({
    defaultValues: { key: '' },
    onSubmit: async ({ value, formApi }) => {
      formApi.reset()
      onClose()
      try {
        await login.mutateAsync({ path: '', body: { key: value.key.trim() } })
      } catch (err) {
        toast.error('Could not sign in with the key', errorText(err))
      }
    },
  })
  return (
    <form
      className="flex flex-col gap-2 rounded-md border border-border p-3"
      onSubmit={(e) => {
        e.preventDefault()
        void form.handleSubmit()
      }}
    >
      <p className="text-label font-normal text-muted-foreground">
        Runs <code className="text-code">{account.key_login_command}</code> with the key on its
        input. Amaru does not store the key, log it or show it again.
      </p>
      <form.Field
        name="key"
        validators={{ onSubmit: ({ value }) => (value.trim() ? undefined : 'Enter the key.') }}
      >
        {(field) => (
          <div className="flex flex-col gap-1">
            <div className="flex flex-col gap-2 sm:flex-row">
              <Input
                type="password"
                autoComplete="off"
                spellCheck={false}
                placeholder="API key"
                aria-label={`API key for ${account.name}`}
                value={field.state.value}
                onChange={(e) => field.handleChange(e.target.value)}
                aria-invalid={field.state.meta.errors.length > 0}
              />
              <div className="flex gap-2">
                <Button type="submit" variant="primary">
                  Sign in with key
                </Button>
                <Button variant="ghost" onClick={onClose}>
                  Close
                </Button>
              </div>
            </div>
            <p role="alert" className="text-label text-destructive">
              {field.state.meta.errors.join(' ')}
            </p>
          </div>
        )}
      </form.Field>
    </form>
  )
}

function RenameForm({ account, onClose }: { account: Account; onClose: () => void }) {
  const rename = useRenameAccount(account.id)
  const [name, setName] = useState(account.name)
  return (
    <form
      className="flex gap-2"
      onSubmit={(e) => {
        e.preventDefault()
        rename.mutate(name, {
          onSuccess: onClose,
          onError: (err) => toast.error('Could not rename the account', errorText(err)),
        })
      }}
    >
      <Input
        value={name}
        onChange={(e) => setName(e.target.value)}
        aria-label="Account name"
        maxLength={80}
      />
      <Button type="submit" variant="primary" disabled={!name.trim() || rename.isPending}>
        Save
      </Button>
      <Button variant="ghost" onClick={onClose}>
        Cancel
      </Button>
    </form>
  )
}

/** Re-check the account and the page when a sign-in ends. */
function useRefreshWhenDone(id: string, running: boolean | undefined) {
  const client = useQueryClient()
  const was = useRef(running)
  useEffect(() => {
    if (was.current && !running) {
      void client.invalidateQueries({ queryKey: keys.accountStatus(id) })
      void client.invalidateQueries({ queryKey: keys.info })
    }
    was.current = running
  }, [running, id, client])
}

function detail(a: Account): string {
  const how = a.builtin
    ? "The CLI's own sign-in"
    : a.method === 'api_key'
      ? 'API key sign-in'
      : 'Browser sign-in'
  const where = a.variable ? ` · ${a.variable}=…/accounts/${a.id}` : ''
  const users = a.used_by.length ? ` · used by ${a.used_by.join(', ')}` : ''
  return `${how} · ${a.runtime}${where}${users}`
}

/** One account: its sign-in status and its sign-in, sign-out and management. */
export function AccountRow({ account: a, installed }: { account: Account; installed: boolean }) {
  const view = useQuery(loginQuery(a.id, a.login)).data
  const login = useLogin(a.id)
  const logout = useLogout(a.id)
  const remove = useDeleteAccount(a.id)
  const status = useQuery(accountStatusQuery(a.id, installed))
  const [keyOpen, setKeyOpen] = useState(false)
  const [renaming, setRenaming] = useState(false)
  useRefreshWhenDone(a.id, view?.running)
  const signedIn = status.data?.signed_in === true
  const busy = login.isPending || view?.running === true

  return (
    <Card className="flex flex-col gap-3 p-4">
      <div className="flex flex-col gap-3 md:flex-row md:items-start md:justify-between">
        <div className="flex min-w-0 flex-col gap-1">
          {renaming ? (
            <RenameForm account={a} onClose={() => setRenaming(false)} />
          ) : (
            <h3 className="flex flex-wrap items-center gap-2 text-control">
              {a.name}
              <Badge tone="muted">{a.provider}</Badge>
              <StatusBadge account={a} installed={installed} />
            </h3>
          )}
          <p className="text-label font-normal break-words text-muted-foreground">{detail(a)}</p>
        </div>
        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            variant="ghost"
            disabled={!installed || status.isFetching}
            onClick={() => void status.refetch()}
          >
            <RefreshCw className={status.isFetching ? 'animate-spin' : undefined} />
            Check
          </Button>
          {a.key_login_command && a.method !== 'browser' ? (
            <Button
              size="sm"
              variant="ghost"
              aria-expanded={keyOpen}
              disabled={!installed || busy}
              onClick={() => setKeyOpen((o) => !o)}
            >
              <KeyRound />
              API key
            </Button>
          ) : null}
          {a.login_command && a.method !== 'api_key' ? (
            <Button
              size="sm"
              variant={signedIn ? 'outline' : 'primary'}
              disabled={!installed || busy}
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
          {signedIn && (a.logout_command || !a.builtin) ? (
            <Confirm
              title={`Sign ${a.name} out?`}
              description={
                a.logout_command ? (
                  <>
                    Runs <code className="text-code">{a.logout_command}</code>. Profiles using it
                    stop taking work until it signs in again.
                  </>
                ) : (
                  'Removes the credentials in its directory. Profiles using it stop taking work until it signs in again.'
                )
              }
              confirm="Sign out"
              destructive
              onConfirm={() =>
                logout.mutate(undefined, {
                  onError: (e) => toast.error('Could not sign out', errorText(e)),
                })
              }
              trigger={
                <Button size="sm" variant="ghost" disabled={logout.isPending || busy}>
                  <LogOut />
                  Sign out
                </Button>
              }
            />
          ) : null}
          {!a.builtin ? (
            <>
              <Button size="sm" variant="ghost" onClick={() => setRenaming(true)}>
                <Pencil />
                Rename
              </Button>
              <Confirm
                title={`Delete ${a.name}?`}
                description="Deletes the account and its directory with the credentials in it."
                confirm="Delete"
                destructive
                onConfirm={() =>
                  remove.mutate(undefined, {
                    onSuccess: () => toast.success(`Deleted ${a.name}`),
                    onError: (e) => toast.error(`Could not delete ${a.name}`, errorText(e)),
                  })
                }
                trigger={
                  <Button size="sm" variant="ghost" disabled={remove.isPending}>
                    <Trash2 />
                    Delete
                  </Button>
                }
              />
            </>
          ) : null}
        </div>
      </div>
      {!installed ? (
        <Callout tone="info">
          {a.runtime} is not installed: install it on the Runtimes tab to sign in.
        </Callout>
      ) : null}
      {keyOpen ? <KeyForm account={a} onClose={() => setKeyOpen(false)} /> : null}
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
    </Card>
  )
}
