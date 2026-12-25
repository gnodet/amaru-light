import { useQuery } from '@tanstack/react-query'
import {
  CircleCheck,
  CircleHelp,
  CircleX,
  FolderLock,
  Globe,
  KeyRound,
  LoaderCircle,
  Lock,
  LogIn,
  LogOut,
  Pencil,
  RefreshCw,
  Trash2,
} from 'lucide-react'
import { useState } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { Callout, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { toast } from '@/components/ui/toast'
import {
  accountStatusQuery,
  loginQuery,
  useDeleteAccount,
  useLogin,
  useLogout,
  useRenameAccount,
} from '@/lib/api/queries'
import type { Account, SignInMethod } from '@/lib/api/types'
import { identityLine, scopeLabel } from '@/lib/agents'
import { AccountProjectsDialog } from './account-projects-dialog'
import { SignInDialog, useRefreshWhenDone } from './account-wizard'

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

function detail(a: Account): string {
  const how = a.builtin
    ? "The CLI's own sign-in"
    : a.method === 'api_key'
      ? 'API key sign-in'
      : 'Browser sign-in'
  const where = a.variable ? ` · ${a.variable}=…/accounts/${a.id}` : ''
  const users = a.used_by.length ? ` · used by ${a.used_by.join(', ')}` : ''
  // The badge says how many; the projects themselves are read here, where
  // keyboard and touch users see them too.
  const only = a.projects?.length ? ` · only for ${a.projects.join(', ')}` : ''
  return `${how} · ${a.runtime}${where}${only}${users}`
}

/** One account: its sign-in status and its sign-in, sign-out and management. */
export function AccountRow({ account: a, installed }: { account: Account; installed: boolean }) {
  const view = useQuery(loginQuery(a.id, a.login)).data
  const login = useLogin(a.id)
  const logout = useLogout(a.id)
  const remove = useDeleteAccount(a.id)
  const status = useQuery(accountStatusQuery(a.id, installed))
  const [signIn, setSignIn] = useState<SignInMethod | null>(null)
  const [renaming, setRenaming] = useState(false)
  const [scoping, setScoping] = useState(false)
  const limited = (a.projects ?? []).length > 0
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
              {view?.running ? (
                <Badge tone="info">
                  <LoaderCircle className="animate-spin" aria-hidden="true" />
                  signing in…
                </Badge>
              ) : (
                <StatusBadge account={a} installed={installed} />
              )}
              <Badge tone="neutral" title={limited ? a.projects.join(', ') : undefined}>
                {limited ? <Lock aria-hidden /> : <Globe aria-hidden />}
                {scopeLabel(a.projects)}
              </Badge>
            </h3>
          )}
          {identityLine(a.identity) ? (
            <p className="text-body-sm break-all">
              <span className="sr-only">Signed in as </span>
              {identityLine(a.identity)}
            </p>
          ) : null}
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
              aria-haspopup="dialog"
              disabled={!installed || busy}
              onClick={() => setSignIn('api_key')}
            >
              <KeyRound />
              API key
            </Button>
          ) : null}
          {a.login_command && a.method !== 'api_key' ? (
            <Button
              size="sm"
              variant={signedIn ? 'outline' : 'primary'}
              aria-haspopup="dialog"
              disabled={!installed || login.isPending}
              onClick={() => {
                setSignIn('browser')
                if (!view?.running)
                  login.mutate(
                    { path: '' },
                    { onError: (e) => toast.error('Could not start the sign-in', errorText(e)) },
                  )
              }}
            >
              <LogIn />
              {view?.running ? 'Continue sign-in' : signedIn ? 'Sign in again' : 'Sign in'}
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
          <Button size="sm" variant="ghost" aria-haspopup="dialog" onClick={() => setScoping(true)}>
            <FolderLock />
            Projects
          </Button>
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
      {scoping ? (
        <AccountProjectsDialog account={a} onOpenChange={(open) => setScoping(open)} />
      ) : null}
      {signIn ? (
        <SignInDialog
          account={a}
          mode={signIn}
          onOpenChange={(open) => (open ? null : setSignIn(null))}
        />
      ) : null}
    </Card>
  )
}
