import { useQuery } from '@tanstack/react-query'
import { KeyRound, Plus } from 'lucide-react'
import { useState } from 'react'
import { Callout, EmptyState, ErrorState } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { accountsQuery, runtimesQuery } from '@/lib/api/queries'
import type { Account } from '@/lib/api/types'
import { sharedIdentities } from '@/lib/agents'
import { AccountWizard } from './account-wizard'
import { AccountRow } from './account-row'

export function AccountsPage() {
  const accounts = useQuery(accountsQuery)
  const runtimes = useQuery(runtimesQuery)
  const [open, setOpen] = useState(false)
  if (accounts.isPending || runtimes.isPending) {
    return (
      <div className="flex flex-col gap-3">
        <Skeleton className="h-24" />
        <Skeleton className="h-24" />
      </div>
    )
  }
  if (!accounts.data || !runtimes.data) {
    const error = accounts.error ?? runtimes.error
    return (
      <ErrorState
        error={error}
        retry={() => {
          void accounts.refetch()
          void runtimes.refetch()
        }}
      />
    )
  }
  const configured = runtimes.data.configured
  const installed = (name: string) => configured.find((r) => r.name === name)?.installed ?? false
  const usable = accounts.data.filter((a) => !a.error)
  const broken = accounts.data.filter((a) => a.error)
  const groups = new Map<string, Account[]>()
  for (const a of usable) {
    const label = `${a.provider} · ${a.runtime}`
    groups.set(label, [...(groups.get(label) ?? []), a])
  }
  const stored = usable.filter((a) => !a.builtin).length
  const shared = sharedIdentities(usable)
  return (
    <div className="flex flex-col gap-4">
      <div className="flex justify-end">
        <Button variant="primary" onClick={() => setOpen(true)} disabled={!configured.length}>
          <Plus />
          Add account
        </Button>
      </div>
      {!stored ? (
        <Card>
          <EmptyState icon={KeyRound} title="No accounts yet">
            Runtimes sign in with their default sign-in until you add one.
          </EmptyState>
        </Card>
      ) : null}
      {shared.map((same) => (
        <Callout
          key={same.accounts.map((a) => a.id).join(' ')}
          tone="warning"
          title="Accounts signed in as the same person"
        >
          {same.accounts.map((a) => a.name).join(', ')} are signed in as {same.email}
          {same.organization ? ` in ${same.organization}` : ''}. They share one usage limit, so
          switching between them does not help.
        </Callout>
      ))}
      {[...groups].map(([label, list]) => (
        <section key={label} className="flex flex-col gap-2" aria-label={label}>
          <h2 className="text-label text-muted-foreground">{label}</h2>
          {list.map((a) => (
            <AccountRow key={a.id} account={a} installed={installed(a.runtime)} />
          ))}
        </section>
      ))}
      {broken.map((a) => (
        <Callout key={a.id} tone="warning" title={a.id}>
          {a.error}
        </Callout>
      ))}
      {open ? <AccountWizard open onOpenChange={setOpen} runtimes={configured} /> : null}
    </div>
  )
}
